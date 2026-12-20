fn main() {
    println!("cargo:rerun-if-changed=assets/aleyo.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/aleyo.ico")
            .set("ProductName", "Aleyo")
            .set("FileDescription", "Aleyo")
            .compile()
            .expect("could not embed the icon");
    }
}
