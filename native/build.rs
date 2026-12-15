fn main() {
    // Vendored RNNoise C library (noise reduction).
    // Compiles unconditionally — the Rust FFI wrapper replaces the `nnnoiseless` crate.
    {
        let vendor = std::path::Path::new("vendor/rnnoise");
        cc::Build::new()
            .include(vendor)
            .define("HAVE_CONFIG_H", None)
            .warnings(false)
            .files([
                vendor.join("denoise.c"),
                vendor.join("rnn.c"),
                vendor.join("rnn_data.c"),
                vendor.join("pitch.c"),
                vendor.join("kiss_fft.c"),
                vendor.join("celt_lpc.c"),
            ])
            .compile("rnnoise");
        println!("cargo:rerun-if-changed=vendor/rnnoise");
    }

    // Feature-gated vendored SpeexDSP AEC (echo cancellation only).
    if std::env::var("CARGO_FEATURE_AEC").is_ok() {
        let vendor = std::path::Path::new("vendor/speexdsp");
        cc::Build::new()
            .files([
                vendor.join("mdf.c"),
                vendor.join("fftwrap.c"),
                vendor.join("smallft.c"),
            ])
            .include(vendor)
            .define("HAVE_CONFIG_H", None)
            .define("FLOATING_POINT", None)
            .define("USE_SMALLFT", None)
            .warnings(false)
            .compile("speexdsp");
        println!("cargo:rerun-if-changed=vendor/speexdsp");
    }
}