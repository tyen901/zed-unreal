fn main() {
    let manifest: toml::Table =
        toml::from_str(include_str!("../extension.toml")).expect("Invalid extension.toml");
    let version = manifest["version"]
        .as_str()
        .expect("Missing extension version");
    println!("cargo:rustc-env=EXTENSION_VERSION={version}");
}
