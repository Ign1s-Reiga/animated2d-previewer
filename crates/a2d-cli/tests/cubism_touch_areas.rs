//! A hit area inferred from a drawable's name picks the motion of that name.

use a2d_core::{AnimationInfo, LoadReport};

#[test]
fn an_inferred_hit_area_selects_its_own_motion() {
    let dir = std::env::temp_dir().join(format!("a2d-touch-areas-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let moc = a2d_cubism::moc3::testing::Builder::new().drawable_ids(&["TouchHead"]).build();
    std::fs::write(dir.join("m.moc3"), moc).expect("moc");
    let motion = r#"{"Version":3,"Meta":{"Duration":1},"Curves":[]}"#;
    for name in ["touch_body", "touch_head"] {
        std::fs::write(dir.join(format!("{name}.motion3.json")), motion).expect("motion");
    }
    let model3 = r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Motions":{
        "a":[{"File":"touch_body.motion3.json"},{"File":"touch_head.motion3.json"}]}}}"#;
    std::fs::write(dir.join("hero.model3.json"), model3).expect("model3");

    let found = a2d_import::import_cubism_files(&dir, &mut LoadReport::new()).expect("imports");
    let _ = std::fs::remove_dir_all(&dir);
    let ir = found.package.model.as_cubism().expect("cubism");
    let animations: Vec<AnimationInfo> =
        ir.motions.iter().map(|m| AnimationInfo { name: m.name.clone(), duration: m.duration, then: None }).collect();
    assert_eq!(ir.hit_areas.len(), 1);
    let picked = a2d_runtime::reaction_candidates(Some(&ir.hit_areas[0].name), &animations, "idle");
    assert_eq!(picked, ["touch_head"]);
}
