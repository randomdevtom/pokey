//! Gives the Windows .exe Pokey's icon (assets/pokey.ico).

fn main() {
    println!("cargo:rerun-if-changed=assets/pokey.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/pokey.ico");
        if let Err(e) = resource.compile() {
            println!("cargo:warning=the .exe gets no icon: {e}");
        }
    }
}
