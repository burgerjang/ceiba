//! The data root override, checked through the real environment; one test, so no other thread reads it.

use ceiba_core::{private, prompts, state, State};

#[test]
fn ceiba_home_moves_the_data_root_and_every_default_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("moved");
    std::env::remove_var("CEIBA_STATE");
    std::env::remove_var("CEIBA_PROMPTS_DIR");
    std::env::set_var("HOME", dir.path());

    std::env::set_var("CEIBA_HOME", &root);
    assert_eq!(private::data_root(), root);
    assert_eq!(state::default_state_path(), root.join("state.json"));
    assert_eq!(prompts::default_prompts_dir(), root.join("prompts"));
    State::update(|state| state.set_label("sid", "kept")).unwrap();
    assert_eq!(
        State::load_from(&root.join("state.json")).label_for("sid"),
        Some("kept")
    );
    assert_eq!(prompts::load_prompt("catchup", "seeded"), "seeded");
    assert!(root.join("prompts").join("catchup.md").is_file());
    assert!(!dir.path().join(".ceiba").exists());

    std::env::remove_var("CEIBA_HOME");
    let fallback = dir.path().join(".ceiba");
    assert_eq!(private::data_root(), fallback);
    assert_eq!(state::default_state_path(), fallback.join("state.json"));
    assert_eq!(prompts::default_prompts_dir(), fallback.join("prompts"));

    std::env::set_var("CEIBA_STATE", dir.path().join("elsewhere.json"));
    std::env::set_var("CEIBA_PROMPTS_DIR", dir.path().join("my-prompts"));
    assert_eq!(
        state::default_state_path(),
        dir.path().join("elsewhere.json")
    );
    assert_eq!(
        prompts::default_prompts_dir(),
        dir.path().join("my-prompts")
    );
}
