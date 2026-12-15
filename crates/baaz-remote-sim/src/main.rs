//! `baaz-remote-sim --state <dir> [--name <mac name>] [--fixtures <dir>] [--list]`
//!
//! A headless Mac. `--state` keeps who it is in a JSON file, so two state
//! dirs are two Macs. `--list` prints the Mac's list snapshot as the phone
//! would receive it and exits. It never starts a provider CLI.

use std::path::PathBuf;

use baaz_remote::wire::{DeviceInfo, HaveList, PhoneHello, PhoneMsg, PROTO};
use baaz_remote_sim::state::SimState;
use baaz_remote_sim::{fixtures_dir, SimMac};

struct Args {
    state: PathBuf,
    name: String,
    fixtures: PathBuf,
    list: bool,
}

fn parse() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let mut state = None;
    let mut name = "Sim Mac".to_owned();
    let mut fixtures = fixtures_dir();
    let mut list = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state" => state = args.next().map(PathBuf::from),
            "--name" => name = args.next().ok_or("--name needs a value")?,
            "--fixtures" => fixtures = args.next().map(PathBuf::from).ok_or("--fixtures needs a dir")?,
            "--list" => list = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Args { state: state.ok_or("--state <dir> is required")?, name, fixtures, list })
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
    let state = match SimState::load_or_create(&args.state, &args.name) {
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
            device: DeviceInfo { name: "sim --list".into() },
            have: HaveList::default(),
        });
        for (_, msg) in mac.handle(0, hello, now()) {
            println!("{}", serde_json::to_string(&msg).unwrap_or_default());
        }
        return;
    }
    eprintln!("baaz-remote-sim: {} serves {} sessions; pass --list to print them", state.name, mac.session_ids().len());
}
