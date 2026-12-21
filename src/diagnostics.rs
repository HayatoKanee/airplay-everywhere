//! Keep a bounded, redacted control history for the current process. No
//! request bodies, headers, client addresses, arbitrary paths or track data.
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::SystemTime;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

static HISTORY: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn recent() -> String {
    HISTORY.lock().unwrap().iter().cloned().collect()
}

pub struct ProtocolLog;

#[derive(Default)]
struct Entry {
    method: Option<&'static str>,
    endpoint: Option<&'static str>,
    status: Option<u64>,
    action: Option<&'static str>,
}

fn known(value: &str, names: &[&'static str]) -> Option<&'static str> {
    names.iter().copied().find(|&name| value == name)
}

impl Visit for Entry {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "status" {
            self.status = Some(value);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "method" => {
                self.method = known(
                    &format!("{value:?}"),
                    &[
                        "GET",
                        "POST",
                        "SETUP",
                        "ANNOUNCE",
                        "RECORD",
                        "OPTIONS",
                        "SET_PARAMETER",
                        "GET_PARAMETER",
                        "TEARDOWN",
                        "FLUSH",
                        "SETRATEANCHORTIME",
                        "SETPEERS",
                        "SETPEERSX",
                        "FLUSHBUFFERED",
                    ],
                )
            }
            "url" => {
                self.endpoint = known(
                    format!("{value:?}").split('?').next().unwrap_or_default(),
                    &[
                        "/info",
                        "/pair-setup",
                        "/pair-verify",
                        "/fp-setup",
                        "/auth-setup",
                        "/pair-pin-start",
                        "/feedback",
                    ],
                )
            }
            "message" => {
                self.action = known(
                    &format!("{value:?}"),
                    &[
                        "AP2 pair-setup M1 received",
                        "AP2 transient pair-setup complete",
                        "AP2 normal pair-setup complete, client key stored",
                        "AP2 pair-verify complete, encrypted RTSP active",
                        "Encrypted RTSP transport activated",
                        "New connection",
                        "Connection closed",
                        "HTTP parse error",
                        "Decryption failed",
                        "Request body deadline exceeded",
                        "Max connections reached",
                        "RTSP response",
                    ],
                )
            }
            _ => {}
        }
    }
}

impl Subscriber for ProtocolLog {
    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        meta.is_event()
            && match meta.target() {
                "shairplay::net::server" => *meta.level() <= tracing::Level::DEBUG,
                "shairplay::raop::handlers_ap2" | "shairplay::raop::connection" => {
                    *meta.level() <= tracing::Level::INFO
                }
                _ => false,
            }
    }

    fn event(&self, event: &Event<'_>) {
        let mut entry = Entry::default();
        event.record(&mut entry);
        let line = match entry.action {
            Some("RTSP response") => format!(
                "{} {} {}",
                entry.method.unwrap_or("other"),
                entry.endpoint.unwrap_or("*"),
                entry.status.unwrap_or_default()
            ),
            Some(action) => action.to_owned(),
            None => return,
        };
        let t = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut history = HISTORY.lock().unwrap();
        if history.len() == 16 {
            history.pop_front();
        }
        history.push_back(format!(
            "\n{:02}:{:02}:{:02}Z {line}",
            t / 3600 % 24,
            t / 60 % 60,
            t % 60
        ));
    }

    // Only events from the transport are enabled. No spans are collected.
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

#[test]
fn keep_only_recognized_operations_and_codes() {
    tracing::subscriber::with_default(ProtocolLog, || {
        tracing::debug!(target: "shairplay::net::server", method = %"POST", url = %"/info?private", status=200u16, "RTSP response");
        tracing::info!(target: "shairplay::raop::handlers_ap2", client_id="private", "AP2 transient pair-setup complete");
        tracing::info!(target: "shairplay::raop::connection", "Encrypted RTSP transport activated");
        tracing::info!(target: "shairplay::raop::handlers_ap2", "private");
        tracing::debug!(target: "shairplay::net::server", method = %"private", url = %"/private", status=404u16, "RTSP response");
    });
    let history = recent();
    assert!(history.contains("POST /info 200"));
    assert!(history.contains("other * 404"));
    assert!(history.contains("AP2 transient pair-setup complete"));
    assert!(history.contains("Encrypted RTSP transport activated"));
    assert!(!history.contains("private"));
}
