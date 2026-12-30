//! A one-triangle ray query on DXVK's device and queue, run once at startup.

use ash::vk;

use super::Interop;
use super::gpu::{Buffer, Res, bytes, check_scratch_alignment, compute_pipeline, err};

const SHADER: &[u8] = include_bytes!("shaders/selftest.spv");

/// The self-test's acceleration structures and buffers, freed when it ends.
struct Gpu {
    device: ash::Device,
    accel: ash::khr::acceleration_structure::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    structures: Vec<vk::AccelerationStructureKHR>,
    buffers: Vec<Buffer>,
}

impl Gpu {
    /// A host-visible buffer holding `data`, by its index in `buffers`.
    fn buffer(&mut self, size: u64, usage: vk::BufferUsageFlags, data: &[u8]) -> Res<usize> {
        let buffer = Buffer::new(&self.device, &self.memory, size, usage, true)?;
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buffer.mapped as *mut u8, data.len()) };
        self.buffers.push(buffer);
        Ok(self.buffers.len() - 1)
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // Each structure before the buffer that backs it.
        for s in self.structures.drain(..) {
            unsafe { self.accel.destroy_acceleration_structure(s, None) };
        }
        for b in self.buffers.drain(..) {
            unsafe { b.destroy(&self.device) };
        }
    }
}

/// Makes an acceleration structure of type `ty` for the one primitive of
/// `geometry`, with its backing and scratch buffers, all `gpu`'s. Returns it
/// with the build that fills it.
fn build<'a>(
    gpu: &mut Gpu,
    ty: vk::AccelerationStructureTypeKHR,
    geometry: &'a [vk::AccelerationStructureGeometryKHR<'a>],
) -> Res<(vk::AccelerationStructureKHR, vk::AccelerationStructureBuildGeometryInfoKHR<'a>)> {
    let info = vk::AccelerationStructureBuildGeometryInfoKHR::default()
        .ty(ty)
        .flags(vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE)
        .mode(vk::BuildAccelerationStructureModeKHR::BUILD)
        .geometries(geometry);
    let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
    unsafe { gpu.accel.get_acceleration_structure_build_sizes(vk::AccelerationStructureBuildTypeKHR::DEVICE, &info, &[1], &mut sizes) };
    let backing = gpu.buffer(sizes.acceleration_structure_size, vk::BufferUsageFlags::ACCELERATION_STRUCTURE_STORAGE_KHR, &[])?;
    let scratch = gpu.buffer(sizes.build_scratch_size + 256, vk::BufferUsageFlags::STORAGE_BUFFER, &[])?;
    let structure = unsafe {
        gpu.accel.create_acceleration_structure(
            &vk::AccelerationStructureCreateInfoKHR::default()
                .buffer(gpu.buffers[backing].buffer)
                .size(sizes.acceleration_structure_size)
                .ty(ty),
            None,
        )
    }
    .map_err(err("create acceleration structure"))?;
    gpu.structures.push(structure);
    let scratch_address = (gpu.buffers[scratch].address + 255) & !255;
    Ok((structure, info.dst_acceleration_structure(structure).scratch_data(vk::DeviceOrHostAddressKHR { device_address: scratch_address })))
}

/// Builds an acceleration structure for one triangle, traces four rays at it
/// from a compute shader and returns their hit distances (-1 for a miss).
// shortcut: the pipeline, pools and layouts made before a failing step are not freed, a one-off leak when the self-test cannot run.
pub fn run(vk_: &Interop) -> Res<[f32; 4]> {
    let instance = vk_.load_instance();
    let device = unsafe { ash::Device::load(instance.fp_v1_0(), vk_.device) };
    let accel = ash::khr::acceleration_structure::Device::new(&instance, &device);
    // The scene's builds are not made without this run passing.
    check_scratch_alignment(&instance, vk_.physical_device)?;
    let memory = unsafe { instance.get_physical_device_memory_properties(vk_.physical_device) };
    let mut gpu = Gpu { device: device.clone(), accel: accel.clone(), memory, structures: Vec::new(), buffers: Vec::new() };
    let d = &device;

    let input = vk::BufferUsageFlags::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_KHR;
    let vertices = gpu.buffer(36, input, bytes(&[0f32, 0., 0., 1., 0., 0., 0., 1., 0.]))?;
    let indices = gpu.buffer(12, input, bytes(&[0u32, 1, 2]))?;
    let results = gpu.buffer(16, vk::BufferUsageFlags::STORAGE_BUFFER, &[])?;

    // Bottom level: the triangle.
    let triangles = vk::AccelerationStructureGeometryTrianglesDataKHR::default()
        .vertex_format(vk::Format::R32G32B32_SFLOAT)
        .vertex_data(vk::DeviceOrHostAddressConstKHR { device_address: gpu.buffers[vertices].address })
        .vertex_stride(12)
        .max_vertex(2)
        .index_type(vk::IndexType::UINT32)
        .index_data(vk::DeviceOrHostAddressConstKHR { device_address: gpu.buffers[indices].address });
    let blas_geometry = [vk::AccelerationStructureGeometryKHR::default()
        .geometry_type(vk::GeometryTypeKHR::TRIANGLES)
        .geometry(vk::AccelerationStructureGeometryDataKHR { triangles })
        .flags(vk::GeometryFlagsKHR::OPAQUE)];
    let (blas, blas_build) = build(&mut gpu, vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL, &blas_geometry)?;
    let blas_address = unsafe {
        accel.get_acceleration_structure_device_address(&vk::AccelerationStructureDeviceAddressInfoKHR::default().acceleration_structure(blas))
    };

    // Top level: one instance of it with the identity transform.
    let instance_data = vk::AccelerationStructureInstanceKHR {
        transform: vk::TransformMatrixKHR { matrix: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.] },
        instance_custom_index_and_mask: vk::Packed24_8::new(0, 0xff),
        instance_shader_binding_table_record_offset_and_flags: vk::Packed24_8::new(
            0,
            vk::GeometryInstanceFlagsKHR::TRIANGLE_FACING_CULL_DISABLE.as_raw() as u8,
        ),
        acceleration_structure_reference: vk::AccelerationStructureReferenceKHR { device_handle: blas_address },
    };
    let instances = gpu.buffer(64, input, bytes(&[instance_data]))?;
    let tlas_geometry = [vk::AccelerationStructureGeometryKHR::default()
        .geometry_type(vk::GeometryTypeKHR::INSTANCES)
        .geometry(vk::AccelerationStructureGeometryDataKHR {
            instances: vk::AccelerationStructureGeometryInstancesDataKHR::default()
                .data(vk::DeviceOrHostAddressConstKHR { device_address: gpu.buffers[instances].address }),
        })];
    let (tlas, tlas_build) = build(&mut gpu, vk::AccelerationStructureTypeKHR::TOP_LEVEL, &tlas_geometry)?;

    // The compute pipeline: binding 0 the scene, binding 1 the results.
    let bindings = [
        vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::ACCELERATION_STRUCTURE_KHR)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(1)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
    ];
    let set_layout = unsafe { d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None) }
        .map_err(err("descriptor set layout"))?;
    let pool_sizes = [
        vk::DescriptorPoolSize { ty: vk::DescriptorType::ACCELERATION_STRUCTURE_KHR, descriptor_count: 1 },
        vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: 1 },
    ];
    let pool = unsafe { d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&pool_sizes), None) }
        .map_err(err("descriptor pool"))?;
    let set = unsafe { d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&[set_layout])) }
        .map_err(err("descriptor set"))?[0];
    let tlases = [tlas];
    let mut scene = vk::WriteDescriptorSetAccelerationStructureKHR::default().acceleration_structures(&tlases);
    let result_info = [vk::DescriptorBufferInfo { buffer: gpu.buffers[results].buffer, offset: 0, range: 16 }];
    let writes = [
        vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::ACCELERATION_STRUCTURE_KHR)
            .descriptor_count(1)
            .push_next(&mut scene),
        vk::WriteDescriptorSet::default().dst_set(set).dst_binding(1).descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&result_info),
    ];
    unsafe { d.update_descriptor_sets(&writes, &[]) };
    let layout = unsafe { d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[set_layout]), None) }
        .map_err(err("pipeline layout"))?;
    let pipeline = compute_pipeline(d, layout, SHADER, None, "compute pipeline")?;

    // Record: build both levels, trace, make the results visible to the host.
    let command_pool = unsafe { d.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(vk_.queue_family), None) }
        .map_err(err("command pool"))?;
    let cmd = unsafe {
        d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(command_pool).command_buffer_count(1))
    }
    .map_err(err("command buffer"))?[0];
    let barrier = |src_stage, src, dst_stage, dst| unsafe {
        d.cmd_pipeline_barrier(
            cmd,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[vk::MemoryBarrier::default().src_access_mask(src).dst_access_mask(dst)],
            &[],
            &[],
        )
    };
    let one = [vk::AccelerationStructureBuildRangeInfoKHR::default().primitive_count(1)];
    unsafe {
        d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
            .map_err(err("begin"))?;
        accel.cmd_build_acceleration_structures(cmd, &[blas_build], &[&one]);
    }
    let build_stage = vk::PipelineStageFlags::ACCELERATION_STRUCTURE_BUILD_KHR;
    barrier(build_stage, vk::AccessFlags::ACCELERATION_STRUCTURE_WRITE_KHR, build_stage, vk::AccessFlags::ACCELERATION_STRUCTURE_READ_KHR);
    unsafe { accel.cmd_build_acceleration_structures(cmd, &[tlas_build], &[&one]) };
    barrier(build_stage, vk::AccessFlags::ACCELERATION_STRUCTURE_WRITE_KHR, vk::PipelineStageFlags::COMPUTE_SHADER, vk::AccessFlags::ACCELERATION_STRUCTURE_READ_KHR);
    unsafe {
        d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
        d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, layout, 0, &[set], &[]);
        d.cmd_dispatch(cmd, 1, 1, 1);
    }
    barrier(vk::PipelineStageFlags::COMPUTE_SHADER, vk::AccessFlags::SHADER_WRITE, vk::PipelineStageFlags::HOST, vk::AccessFlags::HOST_READ);
    unsafe { d.end_command_buffer(cmd) }.map_err(err("end"))?;

    // Submit on DXVK's queue while it is ours, then wait.
    let fence = unsafe { d.create_fence(&vk::FenceCreateInfo::default(), None) }.map_err(err("fence"))?;
    let cmds = [cmd];
    let submitted = vk_.with_queue(|| unsafe { d.queue_submit(vk_.queue, &[vk::SubmitInfo::default().command_buffers(&cmds)], fence) });
    if submitted.is_ok()
        && let Err(e) = super::startup_wait(d, fence, "self-test wait")
    {
        // shortcut: leaks everything the batch uses, which may still be running; a one-off leak when the wait fails.
        std::mem::forget(gpu);
        return Err(e);
    }
    let mut t = [0f32; 4];
    if submitted.is_ok() {
        unsafe { std::ptr::copy_nonoverlapping(gpu.buffers[results].mapped as *const f32, t.as_mut_ptr(), 4) };
    }

    // Nothing is in flight: the batch is done, or was never submitted.
    unsafe {
        d.destroy_fence(fence, None);
        d.destroy_command_pool(command_pool, None);
        d.destroy_pipeline(pipeline, None);
        d.destroy_pipeline_layout(layout, None);
        d.destroy_descriptor_pool(pool, None);
        d.destroy_descriptor_set_layout(set_layout, None);
    }
    submitted.map_err(err("submit"))?;
    Ok(t)
}
