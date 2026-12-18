// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! How a Vertex AI client finds its host, and how it rewrites a request.

use std::sync::Arc;

use super::{Client, ROUTES, Vertex};
use crate::{
    CallError, ConfigError,
    client::{HostSettings, Sealed},
    dispatch::{add_to_header, path_segment, validate_base_url_with_original},
    error::{Detail, RequestError},
    host::{Adapter, BoxFuture, BuildContext, Host, PlatformConfig, Request},
    platforms::{
        GenAiProvider, Platform,
        google::{
            GooglePlatform,
            credential::{GoogleAuth, Project},
        },
        settings::{MessageEndpoint, host_label, segment},
    },
};

impl Platform for GooglePlatform<Vertex> {
    type Client = Client;
}

impl Sealed for GooglePlatform<Vertex> {
    fn settings(&self) -> Option<HostSettings> {
        Some(Arc::new(self.clone()))
    }

    fn drop_credentials(&mut self) {
        self.auth = None;
    }

    fn wrap(client: crate::Client) -> Client {
        Client(client)
    }
}

impl PlatformConfig for GooglePlatform<Vertex> {
    fn label(&self) -> &'static str {
        "Vertex AI"
    }

    fn accepts(&self) -> &'static [&'static str] {
        &[]
    }

    fn authentication(&self) -> &'static str {
        "Google credentials; call `auth` on the platform's own `ClientBuilder`"
    }

    fn resolve(&self, context: &BuildContext<'_>) -> Result<Host, ConfigError> {
        let mut settings = self.clone();
        let region = settings.service.region.as_deref().ok_or_else(|| {
            ConfigError::missing_setting(
                "no region was given; call `region` on the builder, or set CLOUD_ML_REGION and use `from_env`",
            )
        })?;
        let region_segment = segment("region", region)?;
        let project = self.project("no project was given; call `project` on the builder, or set ANTHROPIC_VERTEX_PROJECT_ID and use `from_env`")?;
        let env_base_url = self
            .env
            .base_url
            .as_deref()
            .filter(|_| context.base_url.is_none());
        let base_url = match context.base_url.or(env_base_url) {
            Some(base_url) => base_url.to_owned(),
            None => match host_label("region", region)? {
                "global" => "https://aiplatform.googleapis.com/v1".to_owned(),
                "us" | "eu" => format!("https://aiplatform.{region}.rep.googleapis.com/v1"),
                _ => format!("https://{region}-aiplatform.googleapis.com/v1"),
            },
        };
        // Google's /v1 is stripped so that middleware sees Claude API paths such as /v1/messages.
        let path_end = base_url.find(['?', '#']).unwrap_or(base_url.len());
        let (root, query) = base_url.split_at(path_end);
        let root = root.trim_end_matches('/');
        let stripped = settings.service.stripped_base_url.as_deref();
        let is_copied = !context.base_url_in_code && stripped == Some(root);
        let (root, version) = match root.strip_suffix("/v1") {
            _ if is_copied => (root, "/v1"),
            Some(root) => (root, "/v1"),
            None => (root, ""),
        };
        // `to_builder` copies the base URL in normalized form. The stripped URL is normalized in
        // the same way, so that the `match` above recognizes it in a copied builder.
        settings.service.stripped_base_url = url::Url::parse(root)
            .ok()
            .filter(|_| !version.is_empty())
            .map(|url| url.as_str().trim_end_matches('/').to_owned());
        let base_url = format!("{root}{query}");
        let adapter = RawPredict {
            version,
            region: region_segment,
            project,
            auth: self.credential(context)?,
        };
        if let Some(original) = env_base_url {
            validate_base_url_with_original(
                root.trim_end_matches('/'),
                "ANTHROPIC_VERTEX_BASE_URL",
                original,
            )?;
        }
        let host = Host::new("vertex", "AnthropicVertex", base_url, settings);
        Ok(host
            .extension(GenAiProvider("gcp.vertex_ai"))
            .adapter(adapter))
    }
}

struct RawPredict {
    version: &'static str,
    region: String,
    project: Project,
    auth: Option<GoogleAuth>,
}

impl Adapter for RawPredict {
    fn prepare<'a>(&'a self, request: &'a mut Request) -> BoxFuture<'a, Result<(), CallError>> {
        Box::pin(async move {
            self.rewrite(request).await?;
            self.authorize(request).await
        })
    }

    fn authorize<'a>(&'a self, request: &'a mut Request) -> BoxFuture<'a, Result<(), CallError>> {
        Box::pin(async move {
            if let Some(auth) = &self.auth {
                auth.authorize(request).await?;
            }
            Ok(())
        })
    }
}

impl RawPredict {
    async fn rewrite(&self, request: &mut Request) -> Result<(), CallError> {
        if request.is_rerouted() {
            return Ok(());
        }
        let hint = match request.route() {
            Some(route) if route.starts_with("/v1/user_profiles") => {
                "to send a user profile's ID with a message, set `user_profile_id` in the message params"
            }
            _ => "only messages and token counting are supported",
        };
        ROUTES.check(request, "Vertex AI", hint)?;
        let Some(endpoint) = MessageEndpoint::of(request) else {
            return Ok(());
        };
        request.bytes().await?;
        let mut body = request.json();
        let model = match endpoint {
            MessageEndpoint::CountTokens => "count-tokens:rawPredict".to_owned(),
            MessageEndpoint::Create => {
                let model = body.as_mut().and_then(|body| body.take::<String>("model"));
                let Some(model) = model.filter(|model| !model.is_empty()) else {
                    let message = "the body must be a JSON object with a non-empty `model`, because Vertex AI expects the model in the URL";
                    return Err(RequestError::InvalidPathParam {
                        name: "model".to_owned(),
                        detail: Detail::new(message),
                    }
                    .into());
                };
                let verb = match body.as_ref().and_then(|body| body.get("stream")) {
                    Some(true) => "streamRawPredict",
                    _ => "rawPredict",
                };
                // A ";" in the model ID is encoded, because a server that strips what follows ";"
                // in a path segment would drop `:{verb}`.
                path_segment("model", &format!("{model}:{verb}"))?.replace(';', "%3B")
            }
        };
        let (version, region) = (self.version, &self.region);
        let project = self.project.segment(request.client()).await?;
        request.set_route(&format!(
            "{version}/projects/{project}/locations/{region}/publishers/anthropic/models/{model}"
        ));
        request.remove_query("beta");
        // Google forwards only the last of repeated header lines.
        add_to_header(request.headers_mut(), "anthropic-beta", "", false)?;
        if let Some(mut body) = body {
            if let Some(version) = request.take_header("anthropic-version") {
                body.set_default("anthropic_version", version);
            }
            request.set_json(&body);
        }
        Ok(())
    }
}
