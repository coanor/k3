fn main() {
    println!("cargo::rerun-if-changed=k3.rc");
    println!("cargo::rerun-if-changed=assets/k3.ico");
    println!("cargo::rerun-if-changed=translations");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for("k3.rc", ["k3-gui"], embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the K3 Windows application icon");
    }

    // Windows 的默认主线程栈不足以编译完整的 Slint UI。
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(|| {
            let config = slint_build::CompilerConfiguration::new()
                .with_style("fluent".into())
                .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles)
                .with_bundled_translations("translations")
                .with_default_translation_context(slint_build::DefaultTranslationContext::None);
            slint_build::compile_with_config("ui/app.slint", config)
                .expect("failed to compile K3 GUI");
        })
        .expect("failed to start K3 GUI build worker")
        .join()
        .expect("K3 GUI build worker panicked");
}
