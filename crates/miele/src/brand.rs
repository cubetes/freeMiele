//! Miele's data, mapped onto the shared appliance model.

use crate::{COFFEE_MACHINE, DISHWASHER, TUMBLE_DRYER};
use crate::{COOLERS, Device, activity, name, needs_attention, status_line};
use freemiele::{ApplianceId, BrandId, Kind, Snapshot, Status};

pub const MIELE: BrandId = BrandId("miele");

/// What kind of appliance this is, from Miele's type code.
pub fn kind(d: &Device) -> Kind {
    match d.ident.kind.value_raw {
        COFFEE_MACHINE => Kind::CoffeeMachine,
        1 => Kind::Washer,
        TUMBLE_DRYER => Kind::Dryer,
        24 => Kind::WasherDryer,
        DISHWASHER => Kind::Dishwasher,
        // oven, oven microwave, steam oven, steam oven combi, steam oven microwave, dialog oven
        12 | 13 | 15 | 31 | 45 | 67 => Kind::Oven,
        k if COOLERS.contains(&k) => Kind::Fridge,
        _ => Kind::Other(d.ident.kind.value_localized.clone()),
    }
}

/// The appliance's state in shared terms. The first rule that fits wins; the order matches the
/// tone order of the app cards. Unknown codes are `Ready`, never a panic.
pub fn status(d: &Device) -> Status {
    let s = &d.state;
    let code = s.status.value_raw;
    match code {
        255 => return Status::NotConnected,
        _ if s.signal_failure => return Status::Fault { text: None },
        0 | 1 => return Status::Off,
        5 if COOLERS.contains(&d.ident.kind.value_raw) => return Status::Ready,
        5 => {
            let (programme, phase) = activity(d);
            let [h, m] = s.remaining_time;
            let left = h * 60 + m;
            let done = match s.elapsed_time[..] {
                [eh, em] => eh * 60 + em,
                _ => 0,
            };
            let total = done + left;
            let percent = (d.ident.kind.value_raw != COFFEE_MACHINE && total > 0)
                .then(|| (done * 100 / total) as u8);
            return Status::Running {
                programme,
                phase,
                minutes_left: (left > 0).then_some(left),
                percent,
            };
        }
        _ if needs_attention(d) => return Status::NeedsAttention { reason: None },
        _ => {}
    }
    match code {
        4 => Status::Scheduled {
            starts_in_minutes: match s.start_time[..] {
                [h, m] => h * 60 + m,
                _ => 0,
            },
        },
        6 => Status::Paused,
        7 => Status::Finished,
        _ => Status::Ready,
    }
}

/// An appliance as the shared model sees it; `line` is exactly `status_line`.
pub fn snapshot(id: &str, d: &Device) -> Snapshot {
    Snapshot {
        id: ApplianceId(id.to_string()),
        brand: MIELE,
        kind: kind(d),
        model: d.ident.device_ident_label.tech_type.clone(),
        name: name(d),
        status: status(d),
        line: status_line(d),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Devices;

    const FIXTURES: [(&str, &str); 5] = [
        (
            "devices.dishwasher-waiting",
            include_str!("../../../fixtures/devices.dishwasher-waiting.sample.json"),
        ),
        (
            "devices.fridge-freezer",
            include_str!("../../../fixtures/devices.fridge-freezer.sample.json"),
        ),
        (
            "devices",
            include_str!("../../../fixtures/devices.sample.json"),
        ),
        (
            "devices.states",
            include_str!("../../../fixtures/devices.states.sample.json"),
        ),
        (
            "devices.washer-running",
            include_str!("../../../fixtures/devices.washer-running.sample.json"),
        ),
    ];

    fn variant(s: &Status) -> &'static str {
        match s {
            Status::Off => "Off",
            Status::Ready => "Ready",
            Status::Scheduled { .. } => "Scheduled",
            Status::Running { .. } => "Running",
            Status::Paused => "Paused",
            Status::Finished => "Finished",
            Status::NeedsAttention { .. } => "NeedsAttention",
            Status::Fault { .. } => "Fault",
            Status::NotConnected => "NotConnected",
        }
    }

    #[test]
    fn status_maps_every_sample_device() {
        let want = [
            ("devices.dishwasher-waiting", "000000000007", "Scheduled"),
            ("devices.fridge-freezer", "000000000021", "Ready"),
            ("devices", "000123456789", "Off"),
            ("devices.states", "000000000001", "Off"),
            ("devices.states", "000000000002", "Ready"),
            ("devices.states", "000000000003", "Running"),
            ("devices.states", "000000000004", "Running"),
            ("devices.states", "000000000005", "Finished"),
            ("devices.states", "000000000006", "Fault"),
            ("devices.states", "000000000007", "NotConnected"),
            ("devices.washer-running", "000000000024", "Running"),
        ];
        let mut seen = 0;
        for (fixture, json) in FIXTURES {
            let devices: Devices = serde_json::from_str(json).unwrap();
            for (id, d) in &devices {
                let (_, _, v) = want
                    .iter()
                    .find(|(f, i, _)| *f == fixture && i == id)
                    .unwrap_or_else(|| panic!("no expectation for {fixture} {id}"));
                assert_eq!(variant(&status(d)), *v, "{fixture} {id}");
                seen += 1;
            }
        }
        assert_eq!(seen, want.len());
    }

    #[test]
    fn unknown_status_code_is_ready_not_a_panic() {
        for code in [144, 99] {
            let d: Device = serde_json::from_value(serde_json::json!({
                "ident": {
                    "type": {"value_raw": 1, "value_localized": "Washing machine"},
                    "deviceName": "",
                    "deviceIdentLabel": {"techType": "WWX"}
                },
                "state": {
                    "status": {"value_raw": code, "value_localized": ""},
                    "remainingTime": [0, 0],
                    "signalInfo": false,
                    "signalFailure": false,
                    "remoteEnable": {"fullRemoteControl": false, "mobileStart": false}
                }
            }))
            .unwrap();
            assert_eq!(status(&d), Status::Ready, "code {code}");
        }
    }

    #[test]
    fn snapshot_line_is_status_line() {
        for (_, json) in FIXTURES {
            let devices: Devices = serde_json::from_str(json).unwrap();
            for (id, d) in &devices {
                let s = snapshot(id, d);
                assert_eq!(s.line, status_line(d));
                assert_eq!(s.brand, MIELE);
            }
        }
    }
}
