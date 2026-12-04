//! Obtain the application's optional recorder from the active check span.
use serde_json::Value;
use std::{io, sync::Arc};
use tracing_subscriber::{Registry, registry::LookupSpan};

type Sink = Arc<dyn Fn(&'static str, Value) -> io::Result<u64> + Send + Sync>;

fn recorder() -> Option<(bool, Sink)> {
    tracing::Span::current()
        .with_subscriber(|(id, dispatch)| {
            let registry = dispatch.downcast_ref::<Registry>()?;
            let span = registry.span(id)?;
            span.scope().find_map(|span| {
                if span.metadata().target() != "habeas::authoring::history" {
                    return None;
                }
                span.extensions().get::<(bool, Sink)>().cloned()
            })
        })
        .flatten()
}

pub(super) fn full() -> bool {
    recorder().is_some_and(|(full, _)| full)
}

pub(super) fn emit(
    name: &'static str,
    content: bool,
    fields: impl FnOnce() -> Value,
) -> io::Result<u64> {
    match recorder() {
        Some((full, sink)) if full || !content => sink(name, fields()),
        _ => Ok(0),
    }
}
