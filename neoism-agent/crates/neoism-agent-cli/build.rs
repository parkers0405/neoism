fn main() {
    // Avoid rerunning this Windows resource step for every CLI source edit.
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=../../../misc/windows/neoism.ico");
        println!("cargo:rerun-if-changed=Cargo.toml");
        println!("cargo:rerun-if-changed=../../../Cargo.toml");
        let mut res = winres::WindowsResource::new();
        res.set_icon("../../../misc/windows/neoism.ico");
        res.set("ProductName", "Neoism");
        res.set("FileDescription", "Neoism agent CLI");
        res.compile().expect("Failed to compile Windows resources");
    }
}
