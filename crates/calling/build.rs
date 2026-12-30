use std::io::Write as _;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(embedded_onnxruntime)");
    println!("cargo::rustc-check-cfg=cfg(pipewire_camera_c)");
    println!("cargo::rerun-if-env-changed=CALLING_ONNXRUNTIME_DLL");
    println!("cargo::rerun-if-env-changed=CALLING_ONNXRUNTIME_SO");
    println!("cargo::rerun-if-changed=src/pipewire_camera.c");

    #[cfg(target_os = "linux")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && let Ok(lib) = pkg_config::Config::new()
            .cargo_metadata(false)
            .probe("libpipewire-0.3")
    {
        let mut build = cc::Build::new();
        build.file("src/pipewire_camera.c");
        for path in lib.include_paths {
            build.include(path);
        }
        build.compile("rt_pipewire_camera");
        println!("cargo::rustc-cfg=pipewire_camera_c");
    }
    let (env_var, output_name) = match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => ("CALLING_ONNXRUNTIME_DLL", "onnxruntime.dll.deflate"),
        Ok("linux") => ("CALLING_ONNXRUNTIME_SO", "libonnxruntime.so.deflate"),
        _ => return,
    };
    let Some(library) = std::env::var_os(env_var).filter(|path| !path.is_empty()) else {
        return;
    };
    println!("cargo::rerun-if-changed={}", library.to_string_lossy());
    let bytes = std::fs::read(&library).unwrap_or_else(|error| {
        panic!(
            "{env_var} ({}) is unreadable: {error}",
            library.to_string_lossy()
        )
    });
    let output =
        std::path::Path::new(&std::env::var("OUT_DIR").expect("out dir")).join(output_name);
    let mut encoder = flate2::write::DeflateEncoder::new(
        std::fs::File::create(&output).expect("deflate output"),
        flate2::Compression::best(),
    );
    encoder.write_all(&bytes).expect("deflate written");
    encoder.finish().expect("deflate finished");
    println!("cargo::rustc-cfg=embedded_onnxruntime");
}
