use cubecl_core::{Compiler, prelude::Visibility, server::KernelArguments};
use cubecl_core::{
    WgpuCompilationOptions,
    ir::{ElemType, UIntKind},
};
use cubecl_ir::{DeviceProperties, Type};
use wgpu::Features;

use crate::WgslCompiler;

pub fn bindings(
    repr: &<WgslCompiler as Compiler>::Representation,
    args: &KernelArguments,
) -> (Vec<Visibility>, usize) {
    let mut bindings = repr
        .buffers
        .iter()
        .map(|vis| {
            // When slices are shared, it needs to be read-write if ANY of the slices is read-write,
            // and since we can't be sure, we'll assume everything is read-write.
            if cubecl_server::memory_management::EXCLUSIVE_MEMORY_ONLY {
                *vis
            } else {
                Visibility::ReadWrite
            }
        })
        .collect::<Vec<_>>();
    if !args.info.data.is_empty() {
        bindings.push(Visibility::Read);
    }
    (bindings, 0)
}

/// Request a WGSL device, returning device creation failures.
pub async fn try_request_device(
    adapter: &wgpu::Adapter,
) -> Result<(wgpu::Device, wgpu::Queue), crate::WgpuInitError> {
    let limits = adapter.limits();
    let desc = wgpu::DeviceDescriptor {
        label: None,
        required_features: adapter
            .features()
            .difference(Features::MAPPABLE_PRIMARY_BUFFERS),
        required_limits: limits,
        // The default is MemoryHints::Performance, which tries to do some bigger
        // block allocations. However, we already batch allocations, so we
        // can use MemoryHints::MemoryUsage to lower memory usage.
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        trace: wgpu::Trace::Off,
        // SAFETY: Enabling experimental passthrough shaders.
        experimental_features: unsafe { wgpu::ExperimentalFeatures::enabled() },
    };
    // NEURAWEAVE PATCH: the Vulkan queue's global priority when asked (below).
    #[cfg(all(feature = "vk-priority", not(target_family = "wasm")))]
    if let Some(d) = neuraweave_vk_priority::request(adapter, &desc) {
        return Ok(d);
    }
    adapter
        .request_device(&desc)
        .await
        .map_err(|err| crate::WgpuInitError::RequestDevice {
            message: err.to_string(),
        })
}

/// NEURAWEAVE PATCH (2026-12-05, the read-aloud contention work): THE VULKAN QUEUE'S GLOBAL PRIORITY, asked through
/// `NEURAWEAVE_VK_QUEUE_PRIORITY=medium|high` (anything else or unset: the device as upstream makes it). wgpu-hal's own
/// device creation hook (vulkan::Adapter::open_with_callback, the CreateDeviceCallback) adds VK_KHR_global_priority (or
/// the EXT) and chains a VkDeviceQueueGlobalPriorityCreateInfoKHR on the one queue; wgpu then wraps the opened device
/// (Adapter::create_device_from_hal). By the Vulkan specification a priority above MEDIUM may be refused with
/// VK_ERROR_NOT_PERMITTED without the privilege: a refused device (any error) is made again the upstream way. Said once on
/// stderr either way. REALTIME is never asked. MEASURED 2026-12-05 (RTX 3090 Ti, NVIDIA Windows driver, no elevation):
/// MEDIUM is granted (and is the default, so it changes nothing); HIGH ends the worker process before it says a word (no
/// panic message: the refusal is not caught here), every time. So never set `high` outside a measurement.
#[cfg(all(feature = "vk-priority", not(target_family = "wasm")))]
mod neuraweave_vk_priority {
    use ash::vk;
    use wgpu::hal;

    pub fn request(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)> {
        let priority = match std::env::var("NEURAWEAVE_VK_QUEUE_PRIORITY").as_deref() {
            Ok("medium") => vk::QueueGlobalPriorityKHR::MEDIUM,
            Ok("high") => vk::QueueGlobalPriorityKHR::HIGH,
            _ => return None,
        };
        // SAFETY: the adapter's own hal adapter, used only to open a device on it, released before wgpu wraps the device.
        let open = unsafe {
            let hal_adapter = adapter.as_hal::<hal::api::Vulkan>()?;
            let caps = hal_adapter.physical_device_capabilities();
            let Some(extension) = [vk::KHR_GLOBAL_PRIORITY_NAME, vk::EXT_GLOBAL_PRIORITY_NAME]
                .into_iter()
                .find(|n| caps.supports_extension(n))
            else {
                eprintln!("vulkan queue priority: the device offers no global priority extension; none asked");
                return None;
            };
            // Leaked: the chain must outlive the device's creation (a few bytes, once per process).
            let chained: &'static mut vk::DeviceQueueGlobalPriorityCreateInfoKHR<'static> =
                Box::leak(Box::new(vk::DeviceQueueGlobalPriorityCreateInfoKHR::default().global_priority(priority)));
            let callback: Box<hal::vulkan::CreateDeviceCallback<'static>> = Box::new(move |args| {
                args.extensions.push(extension);
                if let Some(q) = args.queue_create_infos.first_mut() {
                    *q = q.push_next(chained);
                }
            });
            hal_adapter.open_with_callback(desc.required_features, &desc.required_limits, &desc.memory_hints, Some(callback))
        };
        let open = match open {
            Ok(o) => o,
            Err(e) => {
                eprintln!("vulkan queue priority: {:?} refused ({e:?}); the device made without it", priority);
                return None;
            }
        };
        // SAFETY: a device opened on this adapter's own hal adapter with the descriptor's features and limits.
        match unsafe { adapter.create_device_from_hal(open, desc) } {
            Ok(d) => {
                eprintln!("vulkan queue priority: {:?} granted", priority);
                Some(d)
            }
            Err(e) => {
                eprintln!("vulkan queue priority: wrapping the device failed ({e}); the device made without it");
                None
            }
        }
    }
}

pub fn register_wgsl_features(
    adapter: &wgpu::Adapter,
    props: &mut cubecl_ir::DeviceProperties,
    comp_options: &mut WgpuCompilationOptions,
) {
    register_types(props, adapter);
    if props.supports_type(ElemType::UInt(UIntKind::U64)) {
        comp_options.supports_u64 = true;
    }
}

pub fn register_types(props: &mut DeviceProperties, adapter: &wgpu::Adapter) {
    use cubecl_core::ir::{AddressType, ElemType, FloatKind, IntKind};
    use cubecl_ir::features::*;

    props.register_address_type(AddressType::U32);

    let supported_types = [
        ElemType::Index,
        ElemType::UInt(UIntKind::U32),
        ElemType::Int(IntKind::I32),
        ElemType::Float(FloatKind::F32),
        ElemType::Float(FloatKind::Flex32),
        ElemType::Bool,
    ];

    let supported_atomic_types = [ElemType::Int(IntKind::I32), ElemType::UInt(UIntKind::U32)];

    for ty in supported_types {
        props.register_type_usage(ty, TypeUsage::all())
    }

    // Converted through the software polyfill, packed four to a u32. Buffers of fp8 do work at
    // any multiple of four lanes, but `TypeUsage` is per element type and cannot say "buffer,
    // but never scalar", and a scalar fp8 has no WGSL type at all. Callers that want fp8 in
    // memory bind it as `u32` words and reinterpret, which needs no buffer usage.
    for ty in [FloatKind::E4M3, FloatKind::E5M2, FloatKind::UE8M0] {
        props.register_type_usage(ElemType::Float(ty), TypeUsage::Conversion);
    }

    for ty in supported_atomic_types {
        props.register_atomic_type_usage(
            Type::atomic(ty),
            AtomicUsage::LoadStore | AtomicUsage::Exchange | AtomicUsage::Add,
        );
    }

    let feats = adapter.features();

    if feats.contains(wgpu::Features::SHADER_INT64) {
        props.register_type_usage(ElemType::Int(IntKind::I64), TypeUsage::all());
        props.register_type_usage(ElemType::UInt(UIntKind::U64), TypeUsage::all());
    }
    if feats.contains(wgpu::Features::SHADER_F64) {
        props.register_type_usage(ElemType::Float(FloatKind::F64), TypeUsage::all());
    }
    if feats.contains(wgpu::Features::SHADER_F16) {
        props.register_type_usage(ElemType::Float(FloatKind::F16), TypeUsage::all());
    }
    if feats.contains(wgpu::Features::SHADER_FLOAT32_ATOMIC) {
        props.register_atomic_type_usage(
            Type::atomic(ElemType::Float(FloatKind::F32)),
            AtomicUsage::LoadStore | AtomicUsage::Exchange | AtomicUsage::Add,
        );
    }
}
