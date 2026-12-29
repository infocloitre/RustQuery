//! Icône et informations de version de l'exécutable Windows. Le manifeste (Windows 10/11, écrans HD) vient de GPUI.
fn main() {
    println!("cargo:rerun-if-changed=resources");
    #[cfg(windows)]
    {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("resources/rustquery.ico").set("ProductName", "RustQuery").set("FileDescription", "RustQuery").set("LegalCopyright", "Apache-2.0");
        r.compile().expect("ressources Windows");
    }
}
