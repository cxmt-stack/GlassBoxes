// Builds the app icon (assets/glassboxes.ico) into GlassBoxes.exe.
fn main() {
    println!("cargo:rerun-if-changed=assets/glassboxes.rc");
    println!("cargo:rerun-if-changed=assets/glassboxes.ico");
    embed_resource::compile("assets/glassboxes.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
