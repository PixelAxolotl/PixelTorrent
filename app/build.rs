use slint_build::{CompilerConfiguration, EmbedResourcesKind};

fn main() {
    // Fonts and images go inside the exe, so it runs without a ui folder.
    let config = CompilerConfiguration::new().embed_resources(EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).expect("slint compile failed");
}
