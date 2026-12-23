//! An event never contains guest output or the text of a request.

use std::io::{self, Write};

use serde::Serialize;

use crate::images::ImageId;
use crate::names::VmId;
use crate::users::Slot;

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event<'a> {
    ServiceNotStarted {
        reason: String,
    },
    AcceptFailed {
        reason: String,
    },
    ConnectionFailed {
        reason: String,
    },
    ImageDamaged {
        image: &'a ImageId,
        reason: String,
    },
    StartFailed {
        vm: &'a VmId,
        reason: String,
    },
    TeardownFailed {
        vm: &'a VmId,
        slot: Slot,
        reason: String,
    },
    DiskRemovalFailed {
        vm: &'a VmId,
        reason: String,
    },
    CopyStopFailed {
        template: String,
        reason: String,
    },
}

impl Event<'_> {
    pub fn write(&self) {
        // One write per line, so the lines of two threads do not mix.
        // A failed write has no other place to be reported.
        let _ = io::stderr().lock().write_all(self.to_line().as_bytes());
    }

    fn to_line(&self) -> String {
        // Cannot fail: an event has only strings and numbers.
        let mut line = serde_json::to_string(self).expect("an event is valid JSON");
        line.push('\n');
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::examples::image_id;
    use crate::names::examples::vm_id;
    use crate::registry::examples::registry;

    #[test]
    fn each_event_is_one_json_line() {
        let vm = vm_id("run-7");
        let reservation = registry(1).reserve(&vm).unwrap();
        let reason = || "a\n\"b\"".to_owned();
        let image = image_id('a');
        let image_damaged =
            format!(r#"{{"event":"image_damaged","image":"{image}","reason":"a\n\"b\""}}"#);
        let cases = [
            (
                Event::ImageDamaged {
                    image: &image,
                    reason: reason(),
                },
                image_damaged.as_str(),
            ),
            (
                Event::ServiceNotStarted { reason: reason() },
                r#"{"event":"service_not_started","reason":"a\n\"b\""}"#,
            ),
            (
                Event::AcceptFailed { reason: reason() },
                r#"{"event":"accept_failed","reason":"a\n\"b\""}"#,
            ),
            (
                Event::ConnectionFailed { reason: reason() },
                r#"{"event":"connection_failed","reason":"a\n\"b\""}"#,
            ),
            (
                Event::StartFailed {
                    vm: &vm,
                    reason: reason(),
                },
                r#"{"event":"start_failed","vm":"run-7","reason":"a\n\"b\""}"#,
            ),
            (
                Event::TeardownFailed {
                    vm: &vm,
                    slot: reservation.slot(),
                    reason: reason(),
                },
                r#"{"event":"teardown_failed","vm":"run-7","slot":0,"reason":"a\n\"b\""}"#,
            ),
            (
                Event::DiskRemovalFailed {
                    vm: &vm,
                    reason: reason(),
                },
                r#"{"event":"disk_removal_failed","vm":"run-7","reason":"a\n\"b\""}"#,
            ),
            (
                Event::CopyStopFailed {
                    template: "/images/data".to_owned(),
                    reason: reason(),
                },
                r#"{"event":"copy_stop_failed","template":"/images/data","reason":"a\n\"b\""}"#,
            ),
        ];

        for (event, json) in cases {
            assert_eq!(event.to_line(), format!("{json}\n"));
        }
    }
}
