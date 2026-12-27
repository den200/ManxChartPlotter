//! One bad chart, and only that chart.
//!
//! A cell is data from outside. Should reading or drawing one ever panic,
//! the thread it happened on must not go with it: the tile worker's would
//! leave the chart standing still for the rest of the passage, and the
//! loader's would refuse the whole folder.

/// Run `f`; a panic inside comes back as an error naming `what`.
///
/// Nothing that `f` was changing may be used after an error, so it is given
/// only work that builds something new.
pub fn caught<T>(what: &str, f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|panic| {
        let why = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("unknown");
        let message = format!("{what} failed inside Manx: {why}");
        log::error!("{message}");
        message
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_panic_becomes_an_error_that_says_what_and_why() {
        assert_eq!(super::caught("chart A", || 7), Ok(7));
        let nothing: Vec<u8> = Vec::new();
        let e = super::caught("chart A", || nothing[3]).unwrap_err();
        assert!(e.contains("chart A") && e.contains("index is 3"), "{e}");
    }
}
