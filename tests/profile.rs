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

#[test]
fn converging_paths_keep_the_pin_and_future_moves_need_review() {
    let (mut p, _) = fixture();
    let pins = p.overrides.clone();
    let mut next = p.base.clone();
    next.version = "2".into();
    next.rules.get_mut("notes").unwrap().path = "/example/private-notes".into();
    let review = p.review(next.clone()).unwrap();
    assert!(review.conflicts().is_empty());
    assert!(review.changes().unwrap().is_empty());
    review.apply(&mut p).unwrap();
    let restored = Profile::from_json(&p.to_json().unwrap()).unwrap();
    assert_eq!(restored.overrides, pins);
    next.version = "3".into();
    next.rules.get_mut("notes").unwrap().path = "/example".into();
    let review = restored.review(next).unwrap();
    assert_eq!(review.conflicts()["notes"], Conflict::ScopeChanged);
}

#[test]
fn cross_field_scope_changes_require_a_choice_in_both_directions() {
    let (mut p, _) = fixture();
    let before = p.effective().unwrap();
    let mut next = p.base.clone();
    next.version = "2".into();
    next.rules.get_mut("drafts").unwrap().path = "/example".into();
    next.rules.get_mut("notes").unwrap().selection = Selection::Exclude;
    let mut review = p.review(next).unwrap();
    for id in ["drafts", "notes"] {
        assert_eq!(review.conflicts()[id], Conflict::ScopeChanged);
        review.resolve(id, Choice::KeepOwner).unwrap();
    }
    review.apply(&mut p).unwrap();
    assert_eq!(p.effective().unwrap(), before);
    assert_eq!(p.overrides["notes"].selection, Some(Selection::Include));
    assert!(p.overrides["drafts"].path.is_some());
}

#[test]
fn unpinned_removal_and_addition_share_no_identity_even_at_the_same_path() {
    let (mut p, _) = fixture();
    let mut next = p.base.clone();
    next.version = "2".into();
    let data = next.rules.remove("data").unwrap();
    next.rules.insert("replacement".into(), data.clone());
    let review = p.review(next).unwrap();
    let delta = review.changes().unwrap();
    assert_eq!(delta.len(), 2);
    assert_eq!(delta[0].id, "data");
    assert_eq!(delta[0].before.as_ref(), Some(&data));
    assert!(delta[0].after.is_none());
    assert_eq!(delta[1].id, "replacement");
    assert!(delta[1].before.is_none());
    assert_eq!(delta[1].after.as_ref(), Some(&data));
    review.apply(&mut p).unwrap();
    assert_eq!(p.revision, 8);
}

#[test]
fn same_revision_owner_edit_invalidates_review_even_with_identical_effect() {
    let (mut p, _) = fixture();
    let review = p.review(p.base.clone()).unwrap();
    let effective = p.effective().unwrap();
    p.overrides.remove("drafts");
    assert_eq!(p.effective().unwrap(), effective);
    let bytes = p.to_json().unwrap();
    assert_eq!(review.apply(&mut p), Err(Error::Stale));
    assert_eq!(p.to_json().unwrap(), bytes);
}

#[test]
fn effective_collision_never_publishes_a_partial_candidate() {
    let (mut p, _) = fixture();
    let original = p.clone();
    let mut next = p.base.clone();
    next.version = "2".into();
    next.rules.get_mut("data").unwrap().path = p.local["manuals"].path.clone();
    let review = p.review(next).unwrap();
    assert_eq!(review.changes(), Err(Error::InvalidProfile));
    assert_eq!(review.apply(&mut p), Err(Error::InvalidProfile));
    assert_eq!(p, original);
}

#[test]
fn version_bounds_and_revision_overflow_preserve_the_original() {
    let (mut p, mut next) = fixture();
    p.revision = u64::MAX;
    let bytes = p.to_json().unwrap();
    p.review(p.base.clone()).unwrap().apply(&mut p).unwrap();
    assert!(matches!(
        p.review(next.clone()),
        Err(Error::RevisionOverflow)
    ));
    for version in ["0", "02", "+2", " 2", "2.0", "18446744073709551616"] {
        next.version = version.into();
        assert!(matches!(p.review(next.clone()), Err(Error::Version)));
    }
    assert_eq!(p.to_json().unwrap(), bytes);
}

#[test]
fn malformed_snapshots_are_rejected_before_review() {
    let raw = include_str!("../examples/profile.json");
    for (needle, replacement) in [
        ("example-device", "  "),
        ("manuals\":", " \":"),
        ("\"revision\": 7", "\"revision\": -1"),
        ("\"revision\": 7", "\"revision\": 7, \"date\": 0"),
        (
            "\"manuals\":",
            "\"manuals\": {\"path\":\"/old\",\"selection\":\"Exclude\",\"required\":false}, \"manu\\u0061ls\":",
        ),
        ("/example/manuals", "/example/data"),
        ("/example/manuals", "/example/../other"),
        ("/example/manuals", "/example/./other"),
        ("/example/manuals", "/example//other"),
        ("/example/manuals", "/example/other/"),
        ("/example/manuals", "/example/\\u0000"),
        ("/example/manuals", "relative"),
    ] {
        let bad = raw.replace(needle, replacement);
        assert_ne!(bad, raw);
        assert_eq!(
            Profile::from_json(bad.as_bytes()),
            Err(Error::InvalidProfile)
        );
    }
}
