// screencapturekit (through cua-driver) links a Swift bridge that loads
// `@rpath/libswift_Concurrency.dylib`. Its own rpath link arguments do not
// reach a binary from a transitive dependency, so the binary adds the OS's
// Swift runtime folder itself, as cua's own `cua-driver` binary does.
// Without it the binary aborts at load ("Library not loaded").
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
