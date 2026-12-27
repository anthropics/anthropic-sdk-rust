// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::{collections::VecDeque, mem, task::Poll};

use futures_util::stream::try_unfold;
use serde_json::json;

use super::turn::Turn;
use crate::{
    CallError, StreamError,
    call::{RawReply, ReplyBody},
    error::{ErrorEvent, Sent},
    helpers::internal::json::retype,
    streaming::{
        AccumulateError, BetaMessageAccumulator, BodyChunks, ByteStream, ServerSentEvent,
        ServerSentEvents,
    },
    telemetry::CallSpan,
    transport::{Body, Bytes},
    types::beta::messages::{BetaMessage, BetaMessageDeltaEvent, BetaMessageStreamEvent as Event},
    wire::{self, Wire},
};

pub(super) fn join(turn: Turn, mut first: RawReply) -> RawReply {
    let ReplyBody::Streaming(chunks) = first.body else {
        return first;
    };
    let response = http::Response::from_parts(first.head.clone(), chunks);
    let stream = JoinedStream {
        turn,
        response: Response::new(mem::take(&mut first.span), response),
        cut_block_stop: None,
        ready: VecDeque::new(),
    };
    let body = Body::from_stream(try_unfold(stream, JoinedStream::next));
    first.body = ReplyBody::Streaming(BodyChunks::unlimited(body));
    first.head.headers.remove(http::header::CONTENT_LENGTH);
    first.head.extensions.remove::<Sent>();
    first
}

struct JoinedStream {
    turn: Turn,
    response: Response,
    cut_block_stop: Option<ServerSentEvent>,
    ready: VecDeque<ServerSentEvent>,
}

impl JoinedStream {
    async fn next(mut self) -> Result<Option<(Bytes, Self)>, CallError> {
        loop {
            if let Some(frame) = self.ready.pop_front() {
                return Ok(Some((frame.into(), self)));
            }
            let frame = self.response.next().await;
            let Some(frame) = frame.inspect_err(|error| self.response.span.fail(error))? else {
                return Ok(None);
            };
            let event = wire::from_str(frame.data()).ok();
            let event = event.filter(|_| !frame.event().is_empty());
            let event = event.unwrap_or_else(Wire::empty);
            self.response.accumulator.push(&event);
            let message = self.response.accumulator.message_so_far();
            let (Event::MessageStop(_), Some(message)) = (&event, message) else {
                self.forward(event, frame);
                continue;
            };

            self.response.span.read_events::<()>(&Poll::Ready(None));
            self.turn
                .push(message.clone(), self.response.frames.headers());
            if self.turn.prepare_resume() {
                drop(self.response);
                let mut reply = self.turn.send().await?;
                self.response = Response::new(mem::take(&mut reply.span), reply.into_chunks());
            } else {
                self.end_turn();
                self.ready.push_back(frame);
            }
        }
    }

    fn forward(&mut self, event: Event, frame: ServerSentEvent) {
        let is_cut = self.cut_block_stop.is_some();
        match event {
            Event::MessageStart(start) if self.turn.resumes_taken() > 0 => {
                if start.message.stop_reason.is_some() {
                    self.forward_whole_message(&start.message);
                }
            }
            Event::ContentBlockStart(ref start) => {
                let is_first = !mem::replace(&mut self.response.has_blocks, true);
                if !is_cut || !is_first || start.content_block.kind() == "fallback" {
                    self.ready.extend(self.cut_block_stop.take());
                    self.ready.push_back(self.renumber(event, frame));
                }
            }
            Event::ContentBlockDelta(delta) if is_cut && delta.replayed == Some(true) => {}
            Event::ContentBlockDelta(_) => self.ready.push_back(self.renumber(event, frame)),
            Event::ContentBlockStop(ref stop) if stop.incomplete == Some(true) => {
                self.cut_block_stop = Some(self.renumber(event, frame));
            }
            Event::ContentBlockStop(_) => {
                self.cut_block_stop = None;
                self.ready.push_back(self.renumber(event, frame));
            }
            Event::MessageDelta(end) if end.delta.stop_reason.is_some() => {
                self.response.end = Some(end);
            }
            _ => self.ready.push_back(frame),
        }
    }

    fn forward_whole_message(&mut self, message: &BetaMessage) {
        self.ready.extend(self.cut_block_stop.take());
        for (index, block) in message.content.iter().enumerate() {
            for event in [
                json!({ "type": "content_block_start", "index": index, "content_block": block }),
                json!({ "type": "content_block_stop", "index": index, "incomplete": false }),
            ] {
                self.ready.push_back(self.to_frame(wire::from_value(event)));
            }
        }
        self.response.end = Some(wire::from_value(json!({
            "type": "message_delta",
            "delta": {
                "stop_reason": message.stop_reason,
                "stop_sequence": message.stop_sequence,
                "stop_details": message.stop_details,
            },
        })));
    }

    fn end_turn(&mut self) {
        self.ready.extend(self.cut_block_stop.take());
        if let Some(mut end) = self.response.end.take() {
            if self.turn.resumes_taken() > 0 {
                let message = self.turn.message();
                end.usage = Some(retype(&message.usage));
                end.delta.container.clone_from(&message.container);
            }
            self.ready
                .push_back(self.to_frame(Event::MessageDelta(end)));
        }
    }

    /// Returns `frame`, or a copy with a new index if earlier responses had content blocks. An
    /// event with invalid fields is always copied, because the copy has a valid index.
    fn renumber(&self, event: Event, frame: ServerSentEvent) -> ServerSentEvent {
        if self.turn.message().content.is_empty()
            && frame.event() == event.kind()
            && wire::validate(event.view()).is_ok()
        {
            frame
        } else {
            self.to_frame(event)
        }
    }

    fn to_frame(&self, event: Event) -> ServerSentEvent {
        let mut data = json!(event);
        if let Some(index) = event.index() {
            let offset = self.turn.message().content.len() as u64;
            data["index"] = index.saturating_add_unsigned(offset).into();
        }
        ServerSentEvent::new(event.kind(), &data.to_string())
    }
}

struct Response {
    frames: ServerSentEvents,
    sent: Sent,
    span: CallSpan,
    accumulator: BetaMessageAccumulator,
    has_blocks: bool,
    end: Option<BetaMessageDeltaEvent>,
}

impl Response {
    fn new(span: CallSpan, response: http::Response<BodyChunks>) -> Self {
        span.accumulate();
        Self {
            sent: response.extensions().get().cloned().unwrap_or_default(),
            frames: ServerSentEvents::from_stream(ByteStream::from_response(response)),
            span,
            accumulator: BetaMessageAccumulator::new(),
            has_blocks: false,
            end: None,
        }
    }

    async fn next(&mut self) -> Result<Option<ServerSentEvent>, CallError> {
        let frame = self.frames.try_next().await;
        match frame.map_err(StreamError::into_call)? {
            Some(frame) if frame.event() == "error" => {
                let headers = self.frames.headers().clone();
                let error = ErrorEvent::new(&self.sent, headers, frame.data().to_owned());
                Err(CallError::event(error))
            }
            Some(frame) => {
                self.span.event(frame.event(), frame.data());
                Ok(Some(frame))
            }
            None if self.accumulator.is_complete() => Ok(None),
            None => Err(
                CallError::from_body(self.sent.host(), AccumulateError::Incomplete.into())
                    .with_request_id(self.frames.request_id().map(str::to_owned))
                    .retryable_if(self.sent.may_retry),
            ),
        }
    }
}
