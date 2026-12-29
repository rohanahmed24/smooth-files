fn main() {
    println!("cargo:rerun-if-changed=res/smooth-files.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("res/smooth-files.ico");
    res.set("ProductName", "Smooth Files");
    res.set("FileDescription", "Smooth Files");
    res.set("OriginalFilename", "smooth-files.exe");
    res.set("LegalCopyright", "GPL-3.0-only");
    if let Err(e) = res.compile() {
        panic!("failed to compile Windows icon resource: {e}");
    }
}
