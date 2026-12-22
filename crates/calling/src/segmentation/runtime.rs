use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ort::environment::Environment;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use ort::ep::ExecutionProvider as _;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor as OrtTensor;
use tract_onnx::prelude::*;

use super::model::ModelSpec;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::model::Network;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Cpu { threads: usize },
    Gpu,
}

pub trait Runner: Send {
    fn run(&mut self, input: Vec<f32>) -> std::result::Result<Vec<f32>, String>;
}

static ENVIRONMENT: OnceLock<Option<Environment>> = OnceLock::new();

/// The process-wide ONNX Runtime, or `None` when it cannot load; then only tract runs.
pub fn environment() -> Option<&'static Environment> {
    ENVIRONMENT
        .get_or_init(|| {
            builder().and_then(|builder| builder.with_name("segmentation").build().ok())
        })
        .as_ref()
}

#[cfg(target_os = "linux")]
fn builder() -> Option<ort::environment::EnvironmentBuilder> {
    if let Some(path) = std::env::var_os("ORT_DYLIB_PATH") {
        return ort::init_from(path).ok();
    }
    // Linux runtime packages can omit the development symlink. Probe first:
    // ort rc.14's process-wide loader cannot retry a failed init_from.
    // Prefer system libraries so users with OpenVINO/CUDA/ROCm packages keep GPU/NPU acceleration.
    if let Some(path) = [
        "libonnxruntime.so",
        "libonnxruntime.so.1",
        "libonnxruntime.so.1.24",
        "libonnxruntime.so.1.23",
    ]
    .into_iter()
    .find(|name| ort::util::probe(name).is_some_and(|version| version >= ort::MINOR_VERSION))
    {
        return ort::init_from(path).ok();
    }
    let path = super::embedded::onnxruntime_path()?;
    if ort::util::probe(&path).is_some_and(|version| version >= ort::MINOR_VERSION) {
        return ort::init_from(path).ok();
    }
    None
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_library_candidates(current_executable: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(executable_directory) = current_executable.and_then(Path::parent) {
        if let Some(contents_directory) = executable_directory.parent() {
            candidates.push(
                contents_directory
                    .join("Frameworks")
                    .join("libonnxruntime.dylib"),
            );
        }
        candidates.push(executable_directory.join("libonnxruntime.dylib"));
    }
    candidates.push(PathBuf::from("libonnxruntime.dylib"));
    candidates.push(PathBuf::from("/opt/homebrew/lib/libonnxruntime.dylib"));
    candidates.push(PathBuf::from("/usr/local/lib/libonnxruntime.dylib"));
    candidates
}

#[cfg(target_os = "macos")]
fn builder() -> Option<ort::environment::EnvironmentBuilder> {
    if let Some(path) = std::env::var_os("ORT_DYLIB_PATH") {
        return ort::init_from(path).ok();
    }
    let candidates = macos_library_candidates(std::env::current_exe().ok().as_deref());
    for candidate in candidates {
        if candidate.is_absolute() && !candidate.is_file() {
            continue;
        }
        if ort::util::probe(&candidate).is_some_and(|version| version >= ort::MINOR_VERSION) {
            return ort::init_from(candidate).ok();
        }
    }
    None
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn builder() -> Option<ort::environment::EnvironmentBuilder> {
    if let Some(path) = std::env::var_os("ORT_DYLIB_PATH") {
        return ort::init_from(path).ok();
    }
    ort::init_from("libonnxruntime.so").ok()
}

#[cfg(windows)]
fn builder() -> Option<ort::environment::EnvironmentBuilder> {
    let path = super::embedded::onnxruntime_path()?;
    ort::init_from(path).ok()
}

#[cfg(target_os = "linux")]
fn node_is_rw_accessible(path: &str) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path) else {
        return false;
    };
    // Use access(2) rather than open(2) so checking a runtime-suspended DRM
    // render node does not wake a D3cold discrete GPU.
    unsafe { libc::access(c_path.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

#[cfg(target_os = "linux")]
fn drm_node_has_vendor(path: &str, expected_hex: &str) -> bool {
    let Some(name) = path.strip_prefix("/dev/dri/") else {
        return false;
    };
    let vendor_path = format!("/sys/class/drm/{name}/device/vendor");
    std::fs::read_to_string(vendor_path)
        .map(|vendor| vendor.trim().eq_ignore_ascii_case(expected_hex))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn has_accessible_node(paths: &[&str]) -> bool {
    paths.iter().any(|path| node_is_rw_accessible(path))
}

#[cfg(target_os = "linux")]
fn has_accessible_drm_vendor(paths: &[&str], vendor_hex: &str) -> bool {
    paths
        .iter()
        .any(|path| node_is_rw_accessible(path) && drm_node_has_vendor(path, vendor_hex))
}

#[cfg(target_os = "linux")]
fn openvino_device_targets(
    override_device: Option<&str>,
    has_npu: bool,
    has_intel_gpu: bool,
) -> Vec<String> {
    if let Some(device) = override_device.map(str::trim).filter(|s| !s.is_empty()) {
        if device.eq_ignore_ascii_case("CPU") {
            return Vec::new();
        }
        return vec![device.to_owned()];
    }
    let mut targets = Vec::new();
    if has_npu {
        targets.push("NPU".to_owned());
    }
    if has_intel_gpu {
        targets.push("GPU".to_owned());
    }
    targets
}

#[cfg(target_os = "linux")]
fn linux_gpu_candidates() -> Vec<(String, ort::ep::ExecutionProviderDispatch)> {
    const INTEL_PCI_VENDOR: &str = "0x8086";
    const NVIDIA_PCI_VENDOR: &str = "0x10de";
    const NPU_NODES: [&str; 4] = [
        "/dev/accel/accel0",
        "/dev/accel/accel1",
        "/dev/accel/accel2",
        "/dev/accel/accel3",
    ];
    const DRM_RENDER_NODES: [&str; 4] = [
        "/dev/dri/renderD128",
        "/dev/dri/renderD129",
        "/dev/dri/renderD130",
        "/dev/dri/renderD131",
    ];

    let mut candidates = Vec::new();
    if ort::ep::OpenVINO::is_available().unwrap_or(false) {
        let override_device = std::env::var("RUSTY_TEAMS_OPENVINO_DEVICE").ok();
        let targets = openvino_device_targets(
            override_device.as_deref(),
            has_accessible_node(&NPU_NODES),
            has_accessible_drm_vendor(&DRM_RENDER_NODES, INTEL_PCI_VENDOR),
        );
        for device in targets {
            let label = format!("openvino({device})");
            candidates.push((
                label,
                ort::ep::OpenVINO::default()
                    .with_device_type(device)
                    .build()
                    .error_on_failure(),
            ));
        }
    }
    if ort::ep::CUDA::is_available().unwrap_or(false)
        && (node_is_rw_accessible("/dev/nvidiactl")
            || has_accessible_drm_vendor(&DRM_RENDER_NODES, NVIDIA_PCI_VENDOR))
    {
        candidates.push((
            "cuda".to_owned(),
            ort::ep::CUDA::default().build().error_on_failure(),
        ));
    }
    if ort::ep::ROCm::is_available().unwrap_or(false) && node_is_rw_accessible("/dev/kfd") {
        candidates.push((
            "rocm".to_owned(),
            ort::ep::ROCm::default().build().error_on_failure(),
        ));
    }
    if ort::ep::WebGPU::is_available().unwrap_or(false) && has_accessible_node(&DRM_RENDER_NODES) {
        candidates.push((
            "webgpu".to_owned(),
            ort::ep::WebGPU::default().build().error_on_failure(),
        ));
    }
    candidates
}

pub fn gpu_available() -> bool {
    if environment().is_none() {
        return false;
    }
    #[cfg(windows)]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        !linux_gpu_candidates().is_empty()
    }
    #[cfg(target_os = "macos")]
    {
        ort::ep::CoreML::is_available().unwrap_or(false)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

struct OrtRunner {
    session: Session,
    shape: [usize; 4],
}

impl Runner for OrtRunner {
    fn run(&mut self, input: Vec<f32>) -> std::result::Result<Vec<f32>, String> {
        let tensor = OrtTensor::from_array((self.shape.to_vec(), input.into_boxed_slice()))
            .map_err(|error| error.to_string())?;
        let outputs = self
            .session
            .run(ort::inputs![tensor])
            .map_err(|error| error.to_string())?;
        let (_, values) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|error| error.to_string())?;
        Ok(values.to_vec())
    }
}

fn base_builder(
    environment: &Environment,
) -> std::result::Result<ort::session::builder::SessionBuilder, String> {
    let failed = |error: ort::Error<_>| error.to_string();
    Session::builder(environment)
        .map_err(|error| error.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(failed)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn with_static_dimensions(
    builder: ort::session::builder::SessionBuilder,
    spec: &ModelSpec,
) -> std::result::Result<ort::session::builder::SessionBuilder, String> {
    let failed = |error: ort::Error<_>| error.to_string();
    match spec.network {
        Network::MediaPipe => builder
            .with_dimension_override("batch_size", 1)
            .map_err(failed),
        Network::Modnet => builder
            .with_dimension_override("height", spec.height as i64)
            .map_err(failed)?
            .with_dimension_override("width", spec.width as i64)
            .map_err(failed),
    }
}

fn ort_runner(spec: &ModelSpec, device: Device) -> std::result::Result<OrtRunner, String> {
    let environment = environment().ok_or("onnx runtime unavailable")?;
    let failed = |error: ort::Error<_>| error.to_string();
    let session = match device {
        Device::Cpu { threads } => base_builder(environment)?
            .with_intra_threads(threads)
            .map_err(failed)?
            .with_execution_providers([ort::ep::CPU::default().build().error_on_failure()])
            .map_err(failed)?
            .commit_from_memory(spec.bytes())
            .map_err(|error| error.to_string())?,
        #[cfg(windows)]
        Device::Gpu => base_builder(environment)?
            .with_parallel_execution(false)
            .map_err(failed)?
            .with_memory_pattern(false)
            .map_err(failed)?
            .with_execution_providers([ort::ep::DirectML::default().build().error_on_failure()])
            .map_err(failed)?
            .commit_from_memory(spec.bytes())
            .map_err(|error| error.to_string())?,
        #[cfg(target_os = "linux")]
        Device::Gpu => {
            let candidates = linux_gpu_candidates();
            if candidates.is_empty() {
                return Err("no linux gpu/npu execution provider available".to_owned());
            }
            let mut errors = Vec::new();
            let mut created = None;
            for (name, ep) in candidates {
                let attempt = base_builder(environment)
                    .and_then(|builder| with_static_dimensions(builder, spec))
                    .and_then(|builder| builder.with_execution_providers([ep]).map_err(failed))
                    .and_then(|mut builder| {
                        builder
                            .commit_from_memory(spec.bytes())
                            .map_err(|error| error.to_string())
                    });
                match attempt {
                    Ok(session) => {
                        created = Some(session);
                        break;
                    }
                    Err(error) => {
                        errors.push(format!("{name}: {error}"));
                    }
                }
            }
            created.ok_or_else(|| {
                if errors.is_empty() {
                    "no linux gpu/npu execution provider initialized".to_owned()
                } else {
                    errors.join("; ")
                }
            })?
        }
        #[cfg(target_os = "macos")]
        Device::Gpu => {
            let execution_provider = ort::ep::CoreML::default()
                .with_compute_units(ort::ep::coreml::ComputeUnits::All)
                .with_specialization_strategy(
                    ort::ep::coreml::SpecializationStrategy::FastPrediction,
                )
                .build()
                .error_on_failure();
            base_builder(environment)
                .and_then(|builder| with_static_dimensions(builder, spec))
                .and_then(|builder| {
                    builder
                        .with_execution_providers([execution_provider])
                        .map_err(failed)
                })
                .and_then(|mut builder| {
                    builder
                        .commit_from_memory(spec.bytes())
                        .map_err(|error| error.to_string())
                })?
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        Device::Gpu => return Err("no gpu runtime on this platform".to_owned()),
    };
    Ok(OrtRunner {
        session,
        shape: [1, 3, spec.height, spec.width],
    })
}

struct TractRunner {
    plan: std::sync::Arc<TypedRunnableModel>,
    shape: [usize; 4],
}

impl Runner for TractRunner {
    fn run(&mut self, input: Vec<f32>) -> std::result::Result<Vec<f32>, String> {
        let tensor = Tensor::from_shape(&self.shape, &input).map_err(|error| error.to_string())?;
        let outputs = self
            .plan
            .run(tvec!(tensor.into()))
            .map_err(|error| error.to_string())?;
        let values = outputs[0]
            .to_plain_array_view::<f32>()
            .map_err(|error| error.to_string())?;
        Ok(values.iter().copied().collect())
    }
}

fn tract_runner(spec: &ModelSpec) -> TractResult<TractRunner> {
    let model = tract_onnx::onnx().model_for_read(&mut Cursor::new(spec.bytes()))?;
    let symbols: HashMap<_, _> = ["batch_size", "height", "width"]
        .into_iter()
        .zip([1, spec.height, spec.width])
        .map(|(name, value)| (model.symbols.sym(name), TDim::from(value as i64)))
        .collect();
    let plan = model
        .into_typed()?
        .set_symbols(&symbols)?
        .into_optimized()?
        .into_runnable()?;
    Ok(TractRunner {
        plan,
        shape: [1, 3, spec.height, spec.width],
    })
}

pub fn runner(spec: &ModelSpec, device: Device) -> std::result::Result<Box<dyn Runner>, String> {
    match ort_runner(spec, device) {
        Ok(runner) => Ok(Box::new(runner)),
        Err(_) if environment().is_none() && device != Device::Gpu => tract_runner(spec)
            .map(|runner| Box::new(runner) as Box<dyn Runner>)
            .map_err(|error| error.to_string()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub fn tract_only(spec: &ModelSpec) -> Box<dyn Runner> {
    Box::new(tract_runner(spec).expect("tract loads the model"))
}

#[cfg(test)]
mod tests {
    use super::macos_library_candidates;
    use std::path::{Path, PathBuf};

    #[test]
    fn macos_library_candidates_prefers_app_bundle_then_sibling_then_system() {
        let executable = Path::new("/Applications/Rusty Teams.app/Contents/MacOS/teams");
        assert_eq!(
            macos_library_candidates(Some(executable)),
            vec![
                PathBuf::from(
                    "/Applications/Rusty Teams.app/Contents/Frameworks/libonnxruntime.dylib"
                ),
                PathBuf::from("/Applications/Rusty Teams.app/Contents/MacOS/libonnxruntime.dylib"),
                PathBuf::from("libonnxruntime.dylib"),
                PathBuf::from("/opt/homebrew/lib/libonnxruntime.dylib"),
                PathBuf::from("/usr/local/lib/libonnxruntime.dylib"),
            ]
        );
        assert_eq!(
            macos_library_candidates(None),
            vec![
                PathBuf::from("libonnxruntime.dylib"),
                PathBuf::from("/opt/homebrew/lib/libonnxruntime.dylib"),
                PathBuf::from("/usr/local/lib/libonnxruntime.dylib"),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn openvino_prefers_npu_then_gpu_unless_overridden() {
        use super::openvino_device_targets;
        assert_eq!(
            openvino_device_targets(None, true, true),
            vec!["NPU", "GPU"]
        );
        assert_eq!(openvino_device_targets(None, false, true), vec!["GPU"]);
        assert_eq!(openvino_device_targets(None, true, false), vec!["NPU"]);
        assert!(openvino_device_targets(None, false, false).is_empty());
        assert_eq!(
            openvino_device_targets(Some(" GPU.0 "), true, true),
            vec!["GPU.0"]
        );
        assert_eq!(
            openvino_device_targets(Some("   "), true, true),
            vec!["NPU", "GPU"]
        );
        assert!(openvino_device_targets(Some("CPU"), true, true).is_empty());
        assert!(openvino_device_targets(Some(" cpu "), true, true).is_empty());
    }
}
