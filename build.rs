fn main() {
    println!("cargo:rerun-if-changed=assets/dubline.ico");
    rnnoise();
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

/// Xiph RNNoise as generic scalar C, the engine the original runs in WebAssembly.
fn rnnoise() {
    const SOURCES: [&str; 10] = [
        "denoise.c",
        "rnn.c",
        "pitch.c",
        "kiss_fft.c",
        "celt_lpc.c",
        "nnet.c",
        "nnet_default.c",
        "parse_lpcnet_weights.c",
        "rnnoise_data.c",
        "rnnoise_tables.c",
    ];
    println!("cargo:rerun-if-changed=vendor/rnnoise");
    let mut build = cc::Build::new();
    build
        .include("vendor/rnnoise")
        .include("vendor/rnnoise/include")
        .include("vendor/rnnoise/src")
        .define("HAVE_CONFIG_H", None)
        // Denoising a take runs the network for every 10 ms; keep it fast in debug builds too.
        .opt_level(2)
        .warnings(false);
    for source in SOURCES {
        build.file(format!("vendor/rnnoise/src/{source}"));
    }
    build.compile("rnnoise");
}
