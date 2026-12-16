//! Which wgpu adapters this machine exposes, per backend.
//!
//! The M2 CPU miss turns on one question: does the client have a hardware
//! renderer here, or only a software one? The budget runs force
//! `WGPU_BACKEND=vulkan`, so they answer it for Vulkan alone. This probe asks
//! the same question of every backend wgpu can build on, and prints what each
//! one found — so "no GPU" can be read off the client's own adapter list rather
//! than inferred from a driver inventory.
//!
//!   cargo run --example adapters                    # every backend wgpu has
//!   WGPU_BACKEND=gl    cargo run --example adapters # Mesa's GL path only
//!   WGPU_BACKEND=vulkan cargo run --example adapters
//!
//! `WGPU_BACKEND` is wgpu's own switch; `MESA_LOADER_DRIVER_OVERRIDE=d3d12`
//! and `MESA_D3D12_DEFAULT_ADAPTER_NAME` steer Mesa when the GL path is used.
//!
//! No window and no surface: `enumerate_adapters` reports the devices wgpu can
//! open, which is what a renderer choice needs. A fresh [`Instance`] per backend
//! keeps one backend's failure from hiding another's result.
use iced::wgpu;

fn one(label: &str, backends: wgpu::Backends) {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    let adapters = instance.enumerate_adapters(backends);
    println!(
        "{label} (requested {backends:?}): {} adapter(s)",
        adapters.len()
    );
    for adapter in adapters {
        let info = adapter.get_info();
        println!(
            "  backend={:?} type={:?} name={:?} vendor=0x{:04x} device=0x{:04x} driver={:?}",
            info.backend, info.device_type, info.name, info.vendor, info.device, info.driver
        );
    }
}

fn main() {
    // Honour WGPU_BACKEND the way wgpu itself does, so the env var selects one.
    let from_env = wgpu::Backends::from_env();
    match from_env {
        Some(backends) => {
            println!("WGPU_BACKEND={:?} from the environment", backends);
            one("env-selected", backends);
        }
        None => {
            println!("WGPU_BACKEND unset: asking each backend separately");
            one("vulkan", wgpu::Backends::VULKAN);
            one("gl", wgpu::Backends::GL);
        }
    }
}
