fn main() {
    println!("cargo:rerun-if-changed=assets/dubline.ico");
    #[cfg(windows)]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/dubline.ico");
        resource.set("ProductName", "Dubline 2");
        resource.set("FileDescription", "Dubline 2");
        if let Err(error) = resource.compile() {
            println!("cargo:warning=Could not embed the application icon: {error}");
        }
    }
}
