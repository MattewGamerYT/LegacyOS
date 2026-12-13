#![no_std]

//! LegacyOS SPIR-V Validator & Graphics Device Capability Descriptor (`libvulkan_icd.kl`).
//! Validates SPIR-V (`0x07230203`) headers and reports active graphics backend status.
//! Hardware GPU Vulkan ICD command submission is NOT implemented; active rendering runs
//! via UEFI GOP CPU 2D surface fills.

pub const VK_API_VERSION_1_3: u32 = (1 << 22) | (3 << 12);
pub const SPIRV_MAGIC: u32 = 0x0723_0203;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum VkResult {
    Success = 0,
    ErrorOutOfHostMemory = 1,
    ErrorInitializationFailed = 3,
    ErrorDeviceLost = 4,
    ErrorIncompatibleDriver = 9,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum VkPhysicalDeviceType {
    Other = 0,
    IntegratedGpu = 1,
    DiscreteGpu = 2,
    VirtualGpu = 3,
    Cpu = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum VulkanBackendMode {
    SoftwareGopRasterizer = 0,
    VirtualBoxVmsvga = 1,
    AmdRdnaHardwareIcd = 2,
}

#[derive(Debug, Clone, Copy)]
pub struct VkPhysicalDeviceInfo {
    pub api_version: u32,
    pub vendor_id: u32,
    pub device_id: u32,
    pub device_type: VkPhysicalDeviceType,
    pub backend_mode: VulkanBackendMode,
    pub icd_implemented: bool,
    pub max_image_dimension_2d: u32,
    pub max_compute_workgroup_invocations: u32,
    pub hardware_raytracing: bool,
    pub device_name: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct SpirvHeaderInfo {
    pub magic: u32,
    pub version_major: u8,
    pub version_minor: u8,
    pub generator_id: u32,
    pub bound: u32,
    pub word_count: usize,
}

/// Validates a SPIR-V shader binary slice (`OpMagicNumber == 0x07230203`).
pub fn validate_spirv_module(words: &[u32]) -> Result<SpirvHeaderInfo, VkResult> {
    if words.len() < 5 || words[0] != SPIRV_MAGIC {
        return Err(VkResult::ErrorInitializationFailed);
    }
    let ver = words[1];
    Ok(SpirvHeaderInfo {
        magic: words[0],
        version_major: ((ver >> 16) & 0xFF) as u8,
        version_minor: ((ver >> 8) & 0xFF) as u8,
        generator_id: words[2],
        bound: words[3],
        word_count: words.len(),
    })
}

/// Canonical minimal SPIR-V 1.3 compute/fragment module header + OpCapability Shader.
pub const SAMPLE_SPIRV_WORDS: [u32; 8] = [
    SPIRV_MAGIC,
    0x0001_0300, // SPIR-V 1.3
    0x0000_4C4F, // LegacyOS generator ID
    4,           // ID bound
    0,           // schema
    0x0002_0011, // OpCapability (len=2, opcode=17)
    1,           // Capability::Shader
    0x0001_0000, // OpNop
];

#[no_mangle]
pub extern "C" fn vk_icd_negotiate_version(requested: u32) -> u32 {
    if requested <= VK_API_VERSION_1_3 {
        requested
    } else {
        VK_API_VERSION_1_3
    }
}

#[no_mangle]
pub extern "C" fn vk_validate_spirv_ptr(ptr: *const u32, len: usize) -> i32 {
    if ptr.is_null() || len < 5 {
        return VkResult::ErrorInitializationFailed as i32;
    }
    let words = unsafe { core::slice::from_raw_parts(ptr, len) };
    match validate_spirv_module(words) {
        Ok(_) => VkResult::Success as i32,
        Err(e) => e as i32,
    }
}
