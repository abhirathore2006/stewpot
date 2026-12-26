fn main() {
    // Naming the commands makes each of them refused unless a capability allows it.
    let app = tauri_build::AppManifest::new().commands(&["places", "open_place", "add_place", "forget_place"]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(app)).expect("the settings of the app are not valid");
}
