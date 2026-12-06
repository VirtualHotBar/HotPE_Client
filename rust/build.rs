fn main() {
    #[cfg(feature = "_ui")]
    compile_native_ui();
}

#[cfg(feature = "_ui")]
fn compile_native_ui() {
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config)
        .expect("compile HotPE Client native interface");

    let windows_target = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let gnu_target = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
    if windows_target && (cfg!(windows) || gnu_target) {
        println!("cargo:rerun-if-changed=windows.rc");
        println!("cargo:rerun-if-changed=windows.manifest");
        println!("cargo:rerun-if-changed=docs-window.rc");
        println!("cargo:rerun-if-changed=docs-window.manifest");
        println!("cargo:rerun-if-changed=../logo.ico");
        embed_resource::compile_for("windows.rc", ["HotPE_Client"], embed_resource::NONE)
            .manifest_required()
            .expect("compile Windows application resources");
        embed_resource::compile_for("docs-window.rc", ["HotPE_Docs"], embed_resource::NONE)
            .manifest_required()
            .expect("compile Windows documentation viewer resources");
    }
}
