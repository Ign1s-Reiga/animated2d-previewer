//! A hit area inferred from a drawable's name picks the motion of that name, and
//! one no motion is named after still gets a touch reaction.

use a2d_core::{AnimatedModel, LoadReport};

#[test]
fn an_inferred_hit_area_selects_its_own_motion_or_any_touch_one() {
    let dir = std::env::temp_dir().join(format!("a2d-touch-areas-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let moc = a2d_cubism::moc3::testing::Builder::new().drawable_ids(&["TouchHead", "TouchTail"]).build();
    std::fs::write(dir.join("m.moc3"), moc).expect("moc");
    // Every motion says when it hands back, the greeting too.
    let motion = r#"{"Version":3,"Meta":{"Duration":1},"Curves":[],"UserData":[{"Time":0.5,"Value":""}]}"#;
    for name in ["idle", "login", "touch_body", "touch_head"] {
        std::fs::write(dir.join(format!("{name}.motion3.json")), motion).expect("motion");
    }
    let model3 = r#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Motions":{
        "a":[{"File":"touch_body.motion3.json"},{"File":"touch_head.motion3.json"},
             {"File":"idle.motion3.json"},{"File":"login.motion3.json"}]}}}"#;
    std::fs::write(dir.join("hero.model3.json"), model3).expect("model3");

    let found = a2d_import::import_cubism_files(&dir, &mut LoadReport::new()).expect("imports");
    let _ = std::fs::remove_dir_all(&dir);
    let ir = found.package.model.as_cubism().expect("cubism");
    let model = a2d_cubism::GenericCubismModel::load(ir.clone(), "hero");
    let animations = model.animations();
    assert_eq!(animations.iter().filter(|a| a.then.is_some()).count(), 3);
    let picked: Vec<_> = ir
        .hit_areas
        .iter()
        .map(|area| a2d_runtime::reaction_candidates(Some(&area.name), animations, "idle"))
        .collect();
    assert_eq!(picked, [vec!["touch_head"], vec!["touch_body", "touch_head"]]);
}
