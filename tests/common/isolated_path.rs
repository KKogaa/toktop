use std::sync::Once;

/// Points PATH at an empty dir, so a default provider fails instead of running a real CLI.
pub fn no_vendor_clis() {
    static EMPTY_PATH: Once = Once::new();
    EMPTY_PATH.call_once(|| {
        let dir = std::env::temp_dir().join("toktop-test-empty-path");
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("PATH", dir);
    });
}
