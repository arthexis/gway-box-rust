use gway_box::{
    Profile, Selection, Template,
    profile::{Choice, Conflict, Error},
};

fn fixture() -> (Profile, Template) {
    (
        Profile::from_json(include_bytes!("../examples/profile.json")).unwrap(),
        serde_json::from_str(include_str!("../examples/template-v2.json")).unwrap(),
    )
}

#[test]
fn review_preserves_pins_and_local_rules_and_replays_without_revision_churn() {
    let (mut p, next) = fixture();
    let before = p.clone();
    let mut review = p.review(next.clone()).unwrap();
    assert_eq!(review.conflicts()["notes"], Conflict::ScopeChanged);
    assert_eq!(review.changes(), Err(Error::Conflict));
    assert_eq!(
        p.review(next.clone()).unwrap().apply(&mut p),
        Err(Error::Conflict)
    );
    assert_eq!(p, before);
    review.resolve("notes", Choice::KeepOwner).unwrap();
    let changes = review.changes().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].id, "data");
    assert_eq!(
        review.incoming().rules["drafts"].selection,
        Selection::Include
    );
    review.apply(&mut p).unwrap();
    assert_eq!(p.revision, 8);
    assert_eq!(p.local, before.local);
    assert_eq!(p.overrides, before.overrides);
    assert_eq!(p.overrides["drafts"], before.overrides["drafts"]);
    assert_eq!(
        p.effective().unwrap()["drafts"].selection,
        Selection::Exclude
    );
    let bytes = p.to_json().unwrap();
    let mut restored = Profile::from_json(&bytes).unwrap();
    let again = restored.review(next).unwrap();
    assert!(again.changes().unwrap().is_empty());
    again.apply(&mut restored).unwrap();
    assert_eq!(restored.to_json().unwrap(), bytes);
}

#[test]
fn deletion_needs_a_decision_and_stale_review_cannot_replace_newer_state() {
    let (mut p, mut next) = fixture();
    next.rules.remove("notes");
    let mut review = p.review(next.clone()).unwrap();
    assert_eq!(review.conflicts()["notes"], Conflict::Removed);
    review.resolve("notes", Choice::KeepOwner).unwrap();
    let stale = p.review(next).unwrap();
    review.apply(&mut p).unwrap();
    assert_eq!(
        p.local["notes"].path.to_str(),
        Some("/example/private-notes")
    );
    assert_eq!(stale.apply(&mut p), Err(Error::Stale));
}

#[test]
fn required_selection_and_local_collision_cannot_be_silently_overridden() {
    let (mut p, mut next) = fixture();
    next.rules.get_mut("drafts").unwrap().required = true;
    next.rules
        .insert("manuals".into(), p.local["manuals"].clone());
    let mut review = p.review(next).unwrap();
    assert_eq!(review.conflicts()["drafts"], Conflict::Required);
    assert_eq!(review.conflicts()["manuals"], Conflict::LocalIdTaken);
    for id in ["manuals", "drafts"] {
        assert_eq!(review.resolve(id, Choice::KeepOwner), Err(Error::Conflict));
        review.resolve(id, Choice::UseTemplate).unwrap();
    }
    review.resolve("notes", Choice::UseTemplate).unwrap();
    review.apply(&mut p).unwrap();
    assert!(p.local.is_empty() && p.overrides.is_empty());
}

#[test]
fn reject_duplicate_ids_and_version_reuse() {
    let raw = include_str!("../examples/profile.json").replace(
        "\"drafts\": {\"selection\": \"Exclude\"}",
        "\"drafts\": {\"selection\": \"Include\"}, \"drafts\": {\"selection\": \"Exclude\"}",
    );
    assert_eq!(
        Profile::from_json(raw.as_bytes()),
        Err(Error::InvalidProfile)
    );
    let (p, mut next) = fixture();
    next.version = p.base.version.clone();
    assert!(matches!(p.review(next), Err(Error::Version)));
}
