use baaz_core::mcp_servers::{MemorySecrets, SecretStore};
use baaz_remote::pairing::MacSide;
use baaz_remote::replay::Replayed;
use baaz_remote::wire::PushSub;

use super::{FrameRefused, RemoteStore};

fn store() -> (RemoteStore, &'static MemorySecrets, std::path::PathBuf) {
    let secrets: &'static MemorySecrets = Box::leak(Box::default());
    let dir = std::env::temp_dir().join(format!("baaz-remote-store-{}", uuid::Uuid::new_v4()));
    (RemoteStore::new(secrets, &dir), secrets, dir)
}

fn side(id: &str) -> MacSide {
    MacSide { pair_id: id.into(), k_pair: [9; 32], relay_token: vec![1; 32], device_name: "Pixel".into() }
}

const EPOCH: u64 = 1_765_000_000_000 << 16;
const NOW: u64 = 1_765_000_000_000;

#[test]
fn keys_stay_in_the_secret_store() {
    let (store, secrets, dir) = store();
    let identity = store.identity().unwrap();
    assert_eq!(store.identity().unwrap().mac_id(), identity.mac_id(), "made once, then read back");
    store.add_pair(&side("p1"), NOW).unwrap();
    store.set_relay(Some("wss://relay.example".into()), Some("enroll-secret")).unwrap();
    store.set_push_sub("p1", PushSub { endpoint: "https://push".into(), p256dh: "P256DH".into(), auth: "AUTHSECRET".into() }).unwrap();
    assert_eq!(store.pair_key("p1"), Some([9; 32]));
    assert_eq!(store.enroll().as_deref(), Some("enroll-secret"));
    assert_eq!(store.push_sub("p1").unwrap().auth, "AUTHSECRET");

    let on_disk = std::fs::read_to_string(dir.join("remote.json")).unwrap();
    let seed: String = identity.seed().iter().map(|b| format!("{b:02x}")).collect();
    for secret in [seed.as_str(), &"09".repeat(32), "enroll-secret", "P256DH", "AUTHSECRET"] {
        assert!(!on_disk.contains(secret), "remote.json carries {secret}");
    }
    assert!(on_disk.contains("Pixel") && on_disk.contains("wss://relay.example"));
    assert!(secrets.get("pair:p1").is_some() && secrets.get("identity").is_some());
}

#[test]
fn removing_a_phone_forgets_its_key() {
    let (store, secrets, _) = store();
    store.add_pair(&side("p1"), NOW).unwrap();
    store.add_pair(&side("p2"), NOW).unwrap();
    store.remove_pair("p1").unwrap();
    assert_eq!(store.pair_key("p1"), None);
    assert!(secrets.get("pair:p1").is_none());
    assert_eq!(store.accept_frame("p1", EPOCH, 1, NOW), Err(FrameRefused::Unknown));
    let (version, entries) = store.next_allow().unwrap();
    assert_eq!(entries.iter().map(|e| e.pair_id.as_str()).collect::<Vec<_>>(), ["p2"]);
    assert_eq!(store.next_allow().unwrap().0, version + 1, "each upload goes one higher");
}

#[test]
fn replay_window_survives_a_restart() {
    let (store, secrets, dir) = store();
    store.add_pair(&side("p1"), NOW).unwrap();
    store.accept_frame("p1", EPOCH, 1, NOW).unwrap();
    store.accept_frame("p1", EPOCH, 2, NOW).unwrap();
    // A new process reading the same state.
    let again = RemoteStore::new(secrets, &dir);
    assert_eq!(again.accept_frame("p1", EPOCH, 2, NOW), Err(FrameRefused::Replayed(Replayed::Seen)));
    assert_eq!(again.accept_frame("p1", EPOCH, 3, NOW), Ok(()));
    assert_eq!(again.file().pairs[0].last_seen, NOW);
}

#[test]
fn mute_and_hide_details_are_kept() {
    let (store, secrets, dir) = store();
    store.add_pair(&side("p1"), NOW).unwrap();
    assert!(!store.file().hide_details, "off by default");
    store.set_muted("p1", true).unwrap();
    store.set_hide_details(true).unwrap();
    let again = RemoteStore::new(secrets, &dir).file();
    assert!(again.hide_details && again.pairs[0].muted);
}

/// A hello sent before the phone had its build hash names none: the hash
/// the Mac kept from before stays.
#[test]
fn a_hello_without_a_build_keeps_the_one_kept() {
    let (store, _, _dir) = store();
    store.add_pair(&side("p1"), NOW).unwrap();
    store.set_build("p1", "4f9a0c21").unwrap();
    store.set_build("p1", "").unwrap();
    assert_eq!(store.file().pairs[0].build, "4f9a0c21");
    store.set_build("p1", "77aa").unwrap();
    assert_eq!(store.file().pairs[0].build, "77aa");
}

/// The real-Mac suite's secrets file: a file that does not read refuses a
/// write (it never drops the other pairings' secrets), and a `.tmp` left
/// in its place, even a link elsewhere, is never written through.
#[cfg(feature = "probe")]
#[test]
fn the_suites_secrets_file_never_drops_secrets_or_writes_through_a_link() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = std::env::temp_dir().join(format!("bz-secrets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("remote-secrets.json");
    let store = super::StateFileSecrets(file.clone(), std::sync::Mutex::new(()));

    store.set("a", "one").unwrap();
    assert_eq!(store.get("a").as_deref(), Some("one"));
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    // A link where the temporary file goes: the write replaces the link, not its target.
    let elsewhere = dir.join("elsewhere");
    std::fs::write(&elsewhere, "untouched").unwrap();
    std::os::unix::fs::symlink(&elsewhere, file.with_extension("tmp")).unwrap();
    store.set("b", "two").unwrap();
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
    assert_eq!((store.get("a").as_deref(), store.get("b").as_deref()), (Some("one"), Some("two")));

    // A file that does not read: the write is refused and the file kept as it was.
    std::fs::write(&file, b"{not json").unwrap();
    assert!(store.set("c", "three").is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"{not json");
    let _ = std::fs::remove_dir_all(&dir);
}
