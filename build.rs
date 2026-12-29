//! Pone el icono en el .exe de Windows.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=icon/takeout-meta.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("icon/takeout-meta.ico")
        .set("ProductName", "takeout-meta")
        .set("FileDescription", "Google Photos Takeout metadata fixer")
        .compile()
        .expect("no se pudo poner el icono");
}
