use std::fs;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect()
}

#[test]
fn tests_start_the_binary_and_quota_code_only_with_an_isolated_path() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let this = Path::new(file!()).file_name().unwrap();
    let offenders: Vec<PathBuf> = rust_files(&tests)
        .into_iter()
        .filter(|path| path.file_name() != Some(this))
        .filter(|path| {
            let text = fs::read_to_string(path).unwrap();
            let raw_binary = text.contains("CARGO_BIN_EXE_toktop");
            let isolated = text.contains("set_var(\"PATH\"")
                || text.contains("isolated_path::no_vendor_clis()");
            let real_quota = ["SystemRunner", "quota_refresh(", "with_default_providers("]
                .iter()
                .any(|call| text.contains(call))
                && !isolated;
            raw_binary || real_quota
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "use common/toktop_bin.rs or set PATH to a temp dir: {offenders:?}"
    );
}
