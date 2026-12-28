fn main() {
    println!("cargo:rustc-check-cfg=cfg(phone)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    // On the desktop the feature shows the phone's interface in a window.
    let phone = std::env::var_os("CARGO_FEATURE_PHONE").is_some() || os == "android" || os == "ios";
    if phone {
        println!("cargo:rustc-cfg=phone");
    }
    let ui = if phone { "ui/phone/app.slint" } else { "ui/app.slint" };
    let style = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config(ui, style).expect("the interface compiles");
    if os != "windows" {
        return;
    }
    println!("cargo:rerun-if-changed=assets/logo/icons/icon.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/logo/icons/icon.ico")
        // The same as the setup's: signing asks for one name in all files.
        .set("ProductName", "Nadavoria")
        .compile()
        .expect("the exe's icon");
}
