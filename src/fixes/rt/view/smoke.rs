//! Check the same DXVK handoff the traced passes use before installing their hooks.

use ash::vk;
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VERTEX_BUFFER, D3D11_BUFFER_DESC, D3D11_TEXTURE2D_DESC, ID3D11Device};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use super::super::{Interop, startup_wait};
use super::super::gpu::{Buffer, Res, barrier, err};
use super::tracer::{Surface, vulkan_buffer};

/// Write a pixel through D3D11 and read it through Vulkan. A shader resource
/// without UAV binding lets DXVK use a read-only default layout when supported.
pub(in crate::fixes::rt) fn run(interop: &Interop) -> Res<()> {
    const PIXEL: [u8; 4] = [0x23, 0x71, 0xac, 0xf9];
    let device = interop.this.cast::<ID3D11Device>().map_err(|e| format!("ID3D11Device: {e}"))?;
    let context = unsafe { device.GetImmediateContext() }.map_err(|e| format!("GetImmediateContext: {e}"))?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 1,
        Height: 1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.map_err(|e| format!("CreateTexture2D: {e}"))?;
    let texture = texture.ok_or("CreateTexture2D gave no texture")?;
    unsafe { context.UpdateSubresource(&texture, 0, None, PIXEL.as_ptr().cast(), 4, 4) };
    let surface = unsafe { Surface::of(&texture) }?;
    if surface.image == vk::Image::null()
        || surface.format != vk::Format::R8G8B8A8_UNORM
        || !surface.usage.contains(vk::ImageUsageFlags::TRANSFER_SRC)
        || !matches!(surface.layout, vk::ImageLayout::GENERAL | vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL | vk::ImageLayout::READ_ONLY_OPTIMAL)
    {
        return Err(format!("unexpected DXVK image (format {}, usage {:#x}, layout {})", surface.format.as_raw(), surface.usage.as_raw(), surface.layout.as_raw()));
    }

    let instance = interop.load_instance();
    let d = unsafe { ash::Device::load(instance.fp_v1_0(), interop.device) };
    let memory = unsafe { instance.get_physical_device_memory_properties(interop.physical_device) };
    let readback = Buffer::new(&d, &memory, 4, vk::BufferUsageFlags::TRANSFER_DST, true)?;
    // A skipped copy must fail even if the allocation held a previous test pixel.
    unsafe { (readback.mapped as *mut [u8; 4]).write([0; 4]) };
    let mut pool = vk::CommandPool::null();
    let mut fence = vk::Fence::null();
    let mut pending = false;
    let result = (|| unsafe {
        pool = d.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(interop.queue_family), None).map_err(err("pool"))?;
        fence = d.create_fence(&vk::FenceCreateInfo::default(), None).map_err(err("fence"))?;
        let alloc = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
        let cmd = d.allocate_command_buffers(&alloc).map_err(err("command buffer"))?[0];
        let images = [surface.lent()];
        let copy = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 });
        d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default()).map_err(err("begin"))?;
        // relayout emits no dependency when DXVK already uses GENERAL.
        barrier(&d, cmd, vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::TRANSFER);
        Interop::relayout(&d, cmd, &images, false);
        d.cmd_copy_image_to_buffer(cmd, surface.image, vk::ImageLayout::GENERAL, readback.buffer, &[copy]);
        Interop::relayout(&d, cmd, &images, true);
        barrier(&d, cmd, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST);
        d.end_command_buffer(cmd).map_err(err("end"))?;
        interop.submit_after_dxvk(&d, cmd, fence, &images).0.map_err(err("submit"))?;
        pending = true;
        startup_wait(&d, fence, "pixel readback wait")?;
        pending = false;
        let actual = (readback.mapped as *const [u8; 4]).read();
        if actual != PIXEL {
            return Err(format!("DXVK pixel {actual:02x?}, expected {PIXEL:02x?} (layout {})", surface.layout.as_raw()));
        }
        Ok(())
    })();
    if pending {
        // The queue may still reference the image, buffer, pool and fence.
        // Keep the owning COM references and leave Vulkan allocations intact.
        std::mem::forget((surface, texture));
        return result;
    }
    unsafe {
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        readback.destroy(&d);
    }
    result?;
    crate::utils::log(&format!("rt: DXVK texture readback passed (layout {})", surface.layout.as_raw()));
    let desc = D3D11_BUFFER_DESC { ByteWidth: 16, BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32, ..Default::default() };
    let mut buffer = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer)) }.map_err(|e| format!("vertex CreateBuffer: {e}"))?;
    let buffer = buffer.ok_or("CreateBuffer gave no vertex buffer")?;
    let (handle, offset) = unsafe { vulkan_buffer(&buffer) }.ok_or("IDXGIVkInteropBuffer unavailable or GetVulkanBufferInfo failed")?;
    if handle == vk::Buffer::null() || offset % 4 != 0 {
        return Err(format!("invalid DXVK vertex buffer (null: {}, offset {offset})", handle == vk::Buffer::null()));
    }
    Ok(())
}
