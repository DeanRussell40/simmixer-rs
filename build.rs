// Embed the app icon (assets/simmixer.ico, from Dean's #40 logo). Only the
// MSVC build (CI) has a resource compiler; the local GNU build skips it.
fn main() {
    println!("cargo:rerun-if-changed=resources.rc");
    println!("cargo:rerun-if-changed=assets/simmixer.ico");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        embed_resource::compile("resources.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}
