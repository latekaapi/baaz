//! `baaz-remote-sim --state <dir> [--name <mac name>] [--fixtures <dir>] [--list] [--relay ws://127.0.0.1:<port>
//! [--pair <phone app origin> [--pair-answer match|mismatch]]]`
//! `baaz-remote-sim --demo --state <dir> --relay ws://127.0.0.1:<port> --pair <phone app origin>`
//!
//! A headless Mac. `--state` keeps who it is in a JSON file, so two state
//! dirs are two Macs. `--list` prints the Mac's list snapshot as the phone
//! would receive it and exits. `--relay` connects to a local relay, prints
//! `online <mac_id> <name>` once it is in, and serves until the relay goes;
//! the enrollment secret comes from `BAAZ_RELAY_ENROLL`, a stand-in phone's
//! token from `BAAZ_SIM_PROBE_TOKEN`. `--pair` offers one pairing and prints
//! `pair <link>`, `sas <the four emoji>`, then `paired <pair_id>` or
//! `pair_failed <why>`; `--pair-answer` is what the owner taps on the Mac.
//! Each phone's hello prints `hello <pair_id> build <its app's build hash>`.
//! It never starts a provider CLI.
//!
//! `--demo` is a Mac to show the phone with: it is named "Demo Mac", offers
//! a new pairing after each one ends (so any phone may pair), takes the
//! emoji as matching, and answers every command from its scripted model
//! with canned replies — no turn ever runs.

use std::path::PathBuf;

use baaz_remote::wire::{DeviceInfo, HaveList, PhoneHello, PhoneMsg, PROTO};
use baaz_remote_sim::relay::{connect, serve, PairAnswer, PairOffer, RelayOptions, Served};
use baaz_remote_sim::state::SimState;
use baaz_remote_sim::{fixtures_dir, SimMac};

struct Args {
    state: PathBuf,
    name: String,
    fixtures: PathBuf,
    list: bool,
    relay: Option<String>,
    pair: Option<PairOffer>,
    demo: bool,
}

fn parse() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let mut state = None;
    let mut name = None;
    let mut demo = false;
    let mut fixtures = fixtures_dir();
    let mut list = false;
    let mut relay = None;
    let mut pair: Option<PairOffer> = None;
    let mut answer = PairAnswer::Match;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state" => state = args.next().map(PathBuf::from),
            "--name" => name = Some(args.next().ok_or("--name needs a value")?),
            "--demo" => demo = true,
            "--fixtures" => fixtures = args.next().map(PathBuf::from).ok_or("--fixtures needs a dir")?,
            "--list" => list = true,
            "--relay" => relay = Some(args.next().ok_or("--relay needs a ws:// URL")?),
            "--pair" => {
                pair = Some(PairOffer { origin: args.next().ok_or("--pair needs the phone app's origin")?, answer: PairAnswer::Match, again: false })
            }
            "--pair-answer" => {
                answer = match args.next().as_deref() {
                    Some("match") => PairAnswer::Match,
                    Some("mismatch") => PairAnswer::Mismatch,
                    _ => return Err("--pair-answer is match or mismatch".into()),
                }
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if let Some(offer) = pair.as_mut() {
        offer.answer = answer;
        offer.again = demo;
    }
    if demo && (relay.is_none() || pair.is_none()) {
        return Err("--demo needs --relay and --pair".into());
    }
    let name = name.unwrap_or_else(|| if demo { "Demo Mac" } else { "Sim Mac" }.to_owned());
    Ok(Args { state: state.ok_or("--state <dir> is required")?, name, fixtures, list, relay, pair, demo })
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn main() {
    let args = match parse() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("baaz-remote-sim: {error}");
            std::process::exit(2);
        }
    };
    let mut state = match SimState::load_or_create(&args.state, &args.name) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("baaz-remote-sim: cannot keep state in {}: {error}", args.state.display());
            std::process::exit(1);
        }
    };
    let mut mac = SimMac::demo(state.name.clone(), now(), &args.fixtures);
    if args.list {
        let hello = PhoneMsg::Hello(PhoneHello {
            proto: PROTO.into(),
            min: 1,
            max: 1,
            device: DeviceInfo { name: "sim --list".into(), ..DeviceInfo::default() },
            have: HaveList::default(),
        });
        for (_, msg) in mac.handle(0, hello, now()) {
            println!("{}", serde_json::to_string(&msg).unwrap_or_default());
        }
        return;
    }
    if let Some(url) = args.relay {
        let opts = RelayOptions {
            url,
            enroll: std::env::var("BAAZ_RELAY_ENROLL").ok().filter(|s| !s.is_empty()),
            probe_token: std::env::var("BAAZ_SIM_PROBE_TOKEN").ok().filter(|s| !s.is_empty()),
        };
        let result = connect(&mut state, &args.state, &opts).and_then(|connected| {
            println!("online {} {}", state.identity().mac_id(), state.name);
            if args.demo {
                println!("demo: replies are canned; no turn ever runs");
            }
            serve(connected, Served { state: &mut state, dir: &args.state, opts: &opts, mac: &mut mac, offer: args.pair })
        });
        if let Err(error) = result {
            eprintln!("baaz-remote-sim: {error}");
            std::process::exit(1);
        }
        return;
    }
    eprintln!("baaz-remote-sim: {} serves {} sessions; pass --list to print them", state.name, mac.session_ids().len());
}
