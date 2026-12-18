fn main() {
    println!("cargo:rerun-if-changed=../../lang");
    let cfg = slint_build::CompilerConfiguration::new()
        .with_style("cupertino".into())
        // English is the source text; other languages come from lang/<code>/LC_MESSAGES/ops-gui.po.
        .with_bundled_translations("../../lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("../../ui/app.slint", cfg).unwrap();
}
