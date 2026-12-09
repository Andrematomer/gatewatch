fn main() {
    println!("cargo:rerun-if-changed=assets/gatewatch.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/gatewatch.ico");
        res.compile().expect("Failed to compile Windows icon resource");
    }
}
