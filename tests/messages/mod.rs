// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Messages and their streams.

/// The value inside a variant, or a panic that shows what came instead.
macro_rules! variant {
    ($value:expr, $variant:path) => {
        match &$value {
            $variant(inner) => inner,
            other => panic!("{other:?}"),
        }
    };
}

mod accumulator;
mod content;
mod params;
mod round_trips;
mod stream;
mod support;
mod test_doubles;
mod tool_runner;
