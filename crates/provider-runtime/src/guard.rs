//! One line of a provider's output, folded without taking the pump down.
//!
//! A pump calls [`guard_line`] around each stdout fold step. If a step
//! panics, the pump can clear a poisoned fold lock and notify the session
//! that the stream ended.

/// Run `step`, catching a panic. `Err` carries the panic's message.
pub fn guard_line(step: impl FnOnce()) -> Result<(), String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(step)).map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "an unknown panic".to_owned())
    })
}

/// The reason a pump reports when its fold panicked: the session ends as
/// a lost connection, so the next send revives it.
pub fn panic_reason(provider: &str, message: &str) -> String {
    eprintln!("[{provider}] the output reader failed and stopped: {message}");
    format!("Baaz stopped reading {provider}'s output after an internal error")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_caught_with_its_message() {
        assert_eq!(guard_line(|| {}), Ok(()));
        assert_eq!(guard_line(|| panic!("bad frame")), Err("bad frame".to_owned()));
        let owned = String::from("owned");
        assert_eq!(guard_line(move || panic!("{owned}")), Err("owned".to_owned()));
    }
}
