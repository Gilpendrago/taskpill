fn main() {
    slint_build::compile("ui/app-window.slint").expect("Slint build failed");

    println!("cargo:rerun-if-changed=assets/taskpill.ico");
    println!("cargo:rerun-if-changed=assets/taskpill-256.png");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let ver = env!("CARGO_PKG_VERSION");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/taskpill.ico")
            .set("ProductName", "Taskpill")
            .set(
                "FileDescription",
                "Taskpill — Windows Desktop Hub, Transparent Taskbar & Gaming HUD",
            )
            .set("OriginalFilename", "taskpill.exe")
            .set("InternalName", "taskpill")
            .set("LegalCopyright", "GPL-3.0")
            .set("FileVersion", ver)
            .set("ProductVersion", ver);
        res.compile().expect("Failed to embed Windows icon/resources");
    }
}
