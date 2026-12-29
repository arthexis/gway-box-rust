use gway_box::Profile;
const RAW: &str = include_str!("../examples/profile.json");

#[test]
fn reject_control_device() {
    assert!(Profile::from_json(RAW.replace("example-device", r"a\u0000b").as_bytes()).is_err());
}

#[test]
fn reject_control_id() {
    assert!(Profile::from_json(RAW.replace("drafts\":", "drafts\\u0000\":").as_bytes()).is_err());
}

#[test]
fn reject_positional() {
    let input = RAW.replace(r#"{"selection": "Exclude"}"#, r#"[null,"Include"]"#);
    assert!(Profile::from_json(input.as_bytes()).is_err());
}

#[test]
fn reject_invalid_current() {
    let mut p = Profile::from_json(RAW.as_bytes()).unwrap();
    let r = p.review(p.base.clone()).unwrap();
    p.local.get_mut("manuals").unwrap().path = "/example/./manuals".into();
    assert!(p.effective().is_err());
    let before = serde_json::to_vec(&p).unwrap();
    assert_eq!(
        r.apply(&mut p),
        Err(gway_box::profile::Error::InvalidProfile)
    );
    assert_eq!(serde_json::to_vec(&p).unwrap(), before);
}

#[test]
fn identifiers_share_the_same_boundary_in_memory_and_on_the_wire() {
    use gway_box::{DeviceId, Template};
    for control in ['\0', '\n', '\t', '\u{7f}', '\u{85}'] {
        let id = format!("a{control}b");
        assert!(DeviceId::try_from(id.clone()).is_err());
        assert!(serde_json::from_value::<DeviceId>(id.clone().into()).is_err());
        let mut p = Profile::from_json(RAW.as_bytes()).unwrap();
        let rule = p.local.remove("manuals").unwrap();
        p.local.insert(id.clone(), rule.clone());
        assert!(p.effective().is_err());
        assert!(p.to_json().is_err());
        let mut next = p.base.clone();
        next.rules.insert(id, rule);
        let encoded = serde_json::to_string(&next).unwrap();
        assert!(serde_json::from_str::<Template>(&encoded).is_err());
        assert!(
            Profile::from_json(RAW.as_bytes())
                .unwrap()
                .review(next)
                .is_err()
        );
    }
}

#[test]
fn every_record_requires_named_fields() {
    use gway_box::{Override, Rule, Selection, Template};
    assert!(serde_json::from_str::<Rule>(r#"["/example/x","Include",false]"#).is_err());
    assert!(serde_json::from_str::<Override>(r#"[null,"Include"]"#).is_err());
    assert!(serde_json::from_str::<Template>(r#"["1",{}]"#).is_err());
    assert!(
        serde_json::from_str::<Profile>(r#"["example",1,{"version":"1","rules":{}},{},{}]"#)
            .is_err()
    );
    assert!(serde_json::from_str::<Selection>(r#"{"Include":null}"#).is_err());
    let pin: Override = serde_json::from_str(r#"{"selection":"Exclude","path":null}"#).unwrap();
    assert_eq!(pin.selection, Some(Selection::Exclude));
}
