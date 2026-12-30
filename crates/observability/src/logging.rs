use std::{
    io::{self, Write},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Map, Value};
use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{
    EnvFilter, Layer,
    filter::{FilterExt, filter_fn},
    layer::Context,
    prelude::*,
    registry::LookupSpan,
};

/// Initialize the process's single structured stderr stream.
///
/// # Errors
/// Returns an error if another global subscriber has already been installed.
pub fn init(component: &'static str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    subscriber(component, io::stderr()).try_init()?;
    Ok(())
}

/// Construct a local JSON subscriber for embedding and capture-based tests.
/// Uses the same `RUST_LOG` filtering and field protection as [`init`].
#[allow(clippy::redundant_closure_for_method_calls)] // Method pointer is not lifetime-general enough.
pub fn subscriber<W: Write + Send + 'static>(
    component: &'static str,
    writer: W,
) -> impl Subscriber + Send + Sync {
    let filter = EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::registry().with(JsonLayer::new(component, writer).with_filter(
        // Correlation spans must survive target-only RUST_LOG directives, even
        // when events from the observability crate itself are disabled.
        filter_fn(|metadata| metadata.is_span()).or(filter),
    ))
}

#[derive(Default)]
struct Fields(Map<String, Value>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.into());
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().to_owned(), value.into());
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().to_owned(), value.into());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.into());
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().to_owned(), value.into());
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), format!("{value:?}").into());
    }
}

pub struct JsonLayer<W> {
    component: &'static str,
    writer: Mutex<W>,
}

impl<W> JsonLayer<W> {
    pub const fn new(component: &'static str, writer: W) -> Self {
        Self {
            component,
            writer: Mutex::new(writer),
        }
    }
}

impl<S, W> Layer<S> for JsonLayer<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: Write + Send + 'static,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        if let Some(span) = context.span(id) {
            let mut fields = Fields::default();
            attributes.record(&mut fields);
            span.extensions_mut().insert(fields);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        if let Some(span) = context.span(id) {
            let mut extensions = span.extensions_mut();
            if let Some(fields) = extensions.get_mut::<Fields>() {
                values.record(fields);
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        let mut fields = Fields::default();
        if let Some(scope) = context.event_scope(event) {
            for span in scope.from_root() {
                if let Some(parent) = span.extensions().get::<Fields>() {
                    fields.0.extend(parent.0.clone());
                }
            }
        }
        // Event payload cannot replace the host's captured correlation identity.
        let invocation_id = fields
            .0
            .get("invocation_id")
            .cloned()
            .or_else(|| crate::current_id().map(Value::from));
        event.record(&mut fields);
        fields.0.remove("invocation_id");
        if let Some(id) = invocation_id {
            fields.0.insert("invocation_id".to_owned(), id);
        }
        fields
            .0
            .insert("component".to_owned(), self.component.into());
        fields
            .0
            .entry("log_kind")
            .or_insert_with(|| "system".into());
        fields
            .0
            .insert("level".to_owned(), event.metadata().level().as_str().into());
        fields
            .0
            .insert("target".to_owned(), event.metadata().target().into());
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        fields.0.insert(
            "timestamp_ms".to_owned(),
            timestamp.as_secs_f64().mul_add(1000.0, 0.0).into(),
        );
        if let Ok(mut line) = serde_json::to_vec(&fields.0) {
            line.push(b'\n');
            let mut writer = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = writer.write_all(&line);
        }
    }
}
