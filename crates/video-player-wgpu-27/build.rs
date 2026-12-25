fn main() {
    println!("cargo:rustc-check-cfg=cfg(wgpu_27)");
    println!("cargo:rustc-check-cfg=cfg(wgpu_30)");
    println!("cargo:rustc-cfg=wgpu_27");
}
