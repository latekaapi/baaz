//! The sim reaches only a relay on this machine, and its identity is its
//! state dir's: the same dir is the same Mac id, another dir another Mac.

use baaz_remote_sim::relay::local_addr;
use baaz_remote_sim::state::SimState;

#[test]
fn only_local_plain_relays() {
    assert_eq!(local_addr("ws://127.0.0.1:8787").as_deref(), Ok("127.0.0.1:8787"));
    assert_eq!(local_addr("ws://localhost:8787/").as_deref(), Ok("localhost:8787"));
    assert!(local_addr("wss://relay.example.com").is_err());
    assert!(local_addr("ws://relay.example.com:8787").is_err());
    assert!(local_addr("ws://127.0.0.1").is_err(), "the port is required");
}

#[test]
fn identity_belongs_to_the_state_dir() {
    let root = std::env::temp_dir().join(format!("baaz-sim-relay-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    let first = SimState::load_or_create(&a, "A").unwrap().identity().mac_id();
    assert_eq!(SimState::load_or_create(&a, "A").unwrap().identity().mac_id(), first);
    assert_ne!(SimState::load_or_create(&b, "B").unwrap().identity().mac_id(), first);
    std::fs::remove_dir_all(&root).ok();
}
