//! Gives the .exe its icon and details. Does nothing elsewhere.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/baxter.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("assets/baxter.ico")
        .set("ProductName", "baxter")
        // The name that the Task Manager shows
        .set("FileDescription", "baxter")
        .set("LegalCopyright", "GPL-2.0")
        .compile()
        .expect("cannot add the icon and details to the .exe");
}
