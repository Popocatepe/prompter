fn main() {
    println!("cargo:rerun-if-changed=windows");
    println!("cargo:rerun-if-env-changed=CURSURI_ADRESA");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("windows/icon.ico").set_manifest_file("windows/app.manifest").set("ProductName", "Cursuri Offline").set("FileDescription", "Cursuri Offline");
        r.compile().expect("resurse Windows");
    }
}
