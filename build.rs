fn main() {
    println!("cargo:rerun-if-changed=reverie.rc");
    println!("cargo:rerun-if-changed=assets/reverie.ico");

    // The build script can run on macOS or Linux for a Windows target.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_resource::compile_for("reverie.rc", ["reverie"], embed_resource::NONE)
            .manifest_required()
            .expect("embed the Reverie application icon");
    }
}
