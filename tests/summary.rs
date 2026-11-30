use std::fs;

use toktop::cli::summary;
use toktop::sources::{Harness, Roots, Status};

#[test]
fn summary_reports_found_and_missing_harnesses() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".claude/projects")).unwrap();
    fs::create_dir_all(home.path().join(".gemini/antigravity-cli/brain")).unwrap();

    let report = summary(&Roots {
        home: home.path().to_path_buf(),
    });

    let status = |h: Harness| {
        report
            .harnesses
            .iter()
            .find(|s| s.harness == h)
            .unwrap()
            .status
    };
    assert_eq!(status(Harness::ClaudeCode), Status::Found);
    assert_eq!(status(Harness::Agy), Status::Found);
    assert_eq!(status(Harness::Opencode), Status::NotFound);

    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["harnesses"][2]["harness"], "opencode");
    assert_eq!(json["harnesses"][2]["status"], "not_found");
}
