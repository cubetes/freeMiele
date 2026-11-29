//! Miele's data, mapped onto the shared appliance model.

use crate::{Actions, COFFEE_MACHINE, DISHWASHER, Program, TUMBLE_DRYER};
use crate::{COOLERS, Device, activity, get, get_in, name, needs_attention, status_line};
use freemiele::{ApplianceId, Brand, BrandId, Checked, Command, Kind, Outcome, Refusal};
use freemiele::{Snapshot, Status};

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
        _ if s.signal_failure => return Status::Fault { text: None },
        // 8 = failure
        8 => return Status::Fault { text: None },
        1 => return Status::Off,
        255 => return Status::NotConnected,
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
        // 11 = rinse hold
        6 | 11 => Status::Paused,
        7 => Status::Finished,
        // 9 = programme interrupted, 12 = service
        9 | 12 => Status::NeedsAttention { reason: None },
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

/// Miele as a brand: every command is checked against the machine's state right before it is sent.
pub struct Miele {
    token: String,
}

impl Miele {
    pub fn new(token: String) -> Self {
        Miele { token }
    }
}

impl Brand for Miele {
    fn id(&self) -> BrandId {
        MIELE
    }

    /// Reads only: the device, and its actions for power or its list of drinks for a drink.
    /// Never sends anything.
    fn allowed(&self, id: &ApplianceId, command: &Command) -> Result<(), Refusal> {
        // The read's own error names the device's address, so it is not shown.
        let unread =
            |_| Refusal("Couldn't check the appliance, so nothing was sent. Try again.".into());
        let path = format!("/devices/{}", id.0);
        match command {
            Command::PowerOn | Command::PowerOff => {
                let actions: Actions =
                    get(&self.token, &format!("{path}/actions")).map_err(unread)?;
                let d: Device = get(&self.token, &path).map_err(unread)?;
                allowed_for(&d, Some(&actions), &[], command)
            }
            Command::Brew { .. } => {
                let d: Device = get(&self.token, &path).map_err(unread)?;
                // In English, as everywhere drinks are listed.
                let programs: Vec<Program> =
                    get_in(&self.token, &format!("{path}/programs"), "en").map_err(unread)?;
                allowed_for(&d, None, &programs, command)
            }
        }
    }

    fn transmit(&self, id: &ApplianceId, command: &Command, _: Checked) -> crate::Result<Outcome> {
        match command {
            Command::PowerOn => crate::power(&self.token, &id.0, true),
            Command::PowerOff => crate::power(&self.token, &id.0, false),
            // `allowed` has matched the key to a number on the machine's list.
            Command::Brew { programme, .. } => {
                crate::brew(&self.token, &id.0, programme.0.parse()?)
            }
        }
    }
}

/// May `command` go to this machine now? Power needs the machine to offer it (no list, no power).
/// A drink needs Mobile Start switched on at the machine, and the drink on the machine's own list
/// with a name: the page or the command line could ask for any number.
fn allowed_for(
    d: &Device,
    actions: Option<&Actions>,
    programs: &[Program],
    command: &Command,
) -> Result<(), Refusal> {
    match command {
        Command::PowerOn => power_allowed(d, actions, true),
        Command::PowerOff => power_allowed(d, actions, false),
        Command::Brew { .. } if !d.state.remote_enable.mobile_start => Err(Refusal(format!(
            "{} won't start drinks remotely yet: turn on Mobile Start at the machine, then run this again.\n\
             (It seems to switch off after each drink, as a safety step.)",
            name(d)
        ))),
        Command::Brew { programme, .. }
            if !programs
                .iter()
                .any(|p| p.program_id.to_string() == programme.0 && !p.program.is_empty()) =>
        {
            Err(Refusal(format!(
                "{} doesn't offer that drink right now. Pick one from its list.",
                name(d)
            )))
        }
        Command::Brew { .. } => Ok(()),
    }
}

/// Power needs the machine's list of actions to offer it. The device gives the name to refuse with.
fn power_allowed(d: &Device, actions: Option<&Actions>, on: bool) -> Result<(), Refusal> {
    let word = if on { "on" } else { "off" };
    match actions.is_some_and(|a| if on { a.power_on } else { a.power_off }) {
        true => Ok(()),
        false => Err(Refusal(format!(
            "{} can't be turned {word} right now: it's already {word}, or offline.",
            name(d)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Actions, Devices};
    use freemiele::{Command, ProgrammeKey};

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

    /// A washing machine in Miele state `code`, with no flags set.
    fn washer_in(code: i64) -> Device {
        serde_json::from_value(serde_json::json!({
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
        .unwrap()
    }

    #[test]
    fn unknown_status_code_is_ready_not_a_panic() {
        for code in [144, 99] {
            assert_eq!(status(&washer_in(code)), Status::Ready, "code {code}");
        }
    }

    #[test]
    fn failure_interrupted_rinse_hold_and_service_are_not_ready() {
        let want = [
            (8, Status::Fault { text: None }),
            (9, Status::NeedsAttention { reason: None }),
            (11, Status::Paused),
            (12, Status::NeedsAttention { reason: None }),
        ];
        for (code, status_now) in want {
            assert_eq!(status(&washer_in(code)), status_now, "code {code}");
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

    fn coffee_machine(mobile_start: bool) -> Device {
        let mut m: Devices =
            serde_json::from_str(include_str!("../../../fixtures/devices.sample.json")).unwrap();
        let mut d = m.remove("000123456789").unwrap();
        d.state.remote_enable.mobile_start = mobile_start;
        d
    }

    fn flat_white() -> Command {
        brew("24012")
    }

    fn menu() -> Vec<Program> {
        serde_json::from_str(include_str!("../../../fixtures/programs.sample.json")).unwrap()
    }

    fn brew(programme: &str) -> Command {
        Command::Brew {
            programme: ProgrammeKey(programme.into()),
            name: "Flat white".into(),
        }
    }

    #[test]
    fn brew_needs_a_named_programme_on_the_machines_list() {
        let d = coffee_machine(true);
        let no_drink =
            "CM6160 Coffee Machine doesn't offer that drink right now. Pick one from its list.";
        // Listed and named.
        assert_eq!(allowed_for(&d, None, &menu(), &brew("24012")), Ok(()));
        // Not on the list.
        let e = allowed_for(&d, None, &menu(), &brew("99999")).unwrap_err();
        assert_eq!(e.0, no_drink);
        // On the list, but without a name: it must not start by accident.
        let e = allowed_for(&d, None, &menu(), &brew("24050")).unwrap_err();
        assert_eq!(e.0, no_drink);
        // A key that is not one of Miele's numbers, or is written another way.
        for key in ["flat white", "", "024012", "+24012"] {
            let e = allowed_for(&d, None, &menu(), &brew(key)).unwrap_err();
            assert_eq!(e.0, no_drink, "{key:?}");
        }
        // No list at all.
        let e = allowed_for(&d, None, &[], &brew("24012")).unwrap_err();
        assert_eq!(e.0, no_drink);
    }

    #[test]
    fn brew_refused_when_mobile_start_off() {
        let e = allowed_for(&coffee_machine(false), None, &menu(), &flat_white()).unwrap_err();
        assert_eq!(
            e.0,
            "CM6160 Coffee Machine won't start drinks remotely yet: turn on Mobile Start at the \
             machine, then run this again.\n(It seems to switch off after each drink, as a safety step.)"
        );
    }

    #[test]
    fn brew_allowed_when_mobile_start_on() {
        assert_eq!(
            allowed_for(&coffee_machine(true), None, &menu(), &flat_white()),
            Ok(())
        );
    }

    #[test]
    fn power_on_refused_when_not_offered() {
        let d = coffee_machine(true);
        let off_only = Actions {
            power_on: false,
            power_off: true,
        };
        let e = allowed_for(&d, Some(&off_only), &[], &Command::PowerOn).unwrap_err();
        assert_eq!(
            e.0,
            "CM6160 Coffee Machine can't be turned on right now: it's already on, or offline."
        );
        // Without the appliance's list of actions, power is never sent.
        let e = allowed_for(&d, None, &[], &Command::PowerOff).unwrap_err();
        assert_eq!(
            e.0,
            "CM6160 Coffee Machine can't be turned off right now: it's already off, or offline."
        );
    }

    #[test]
    fn power_off_allowed_when_offered() {
        let d = coffee_machine(false);
        let off_only = Actions {
            power_on: false,
            power_off: true,
        };
        assert_eq!(
            allowed_for(&d, Some(&off_only), &[], &Command::PowerOff),
            Ok(())
        );
        // The sample offers on, not off.
        let sample: Actions =
            serde_json::from_str(include_str!("../../../fixtures/actions.sample.json")).unwrap();
        assert_eq!(
            allowed_for(&d, Some(&sample), &[], &Command::PowerOn),
            Ok(())
        );
        assert!(allowed_for(&d, Some(&sample), &[], &Command::PowerOff).is_err());
    }
}
