//! Rectangle rendering — SDF rounded-rect Vulkan pipeline.
//!
//! Mirrors `rectangle.c` / `rectangle.h` from the C source.

use crate::app_state::SiError;
use crate::color::to_linear;
use crate::render;
use crate::shaders;
use ash::vk;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Quads × 6 vertices. Generous: a styled list draws backgrounds and four border
/// edges per row, and going over only loses rectangles.
const MAX_RECT_VERTICES: usize = 4096 * 6;

/// Say once when a frame runs out of rectangles, because the only other sign is a
/// highlight or a checkbox quietly missing from the screen.
fn warn_rect_overflow() {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!("rectangle buffer full ({MAX_RECT_VERTICES} vertices), dropping rectangles");
    }
}

// ---------------------------------------------------------------------------
// Vertex layout (must match shaders/rectangle.vert attributes)
// ---------------------------------------------------------------------------

/// Per-vertex data for the rectangle pipeline.
/// Attribute layout: pos(vec2)@0, color(vec4)@8, cornerRadius(vec2)@24,
///                   rectSize(vec2)@32, local(vec2)@40
#[repr(C)]
pub struct RectVertex {
    pub pos: [f32; 2],           // screen-space pixel position
    pub color: [f32; 4],         // linear RGBA
    pub corner_radius: [f32; 2], // x=radius, y=unused
    pub rect_size: [f32; 2],     // width, height
    /// This corner in the rectangle's own space, (0, 0) at its top left. The shape is
    /// cut there, so a rotated or scaled rectangle keeps its rounded corners.
    pub local: [f32; 2],
}

/// `0xRRGGBBAA` as floats, still sRGB. The shaders take [`to_linear`] instead.
pub(crate) fn rgba(color: u32) -> [f32; 4] {
    [
        ((color >> 24) & 0xFF) as f32 / 255.0,
        ((color >> 16) & 0xFF) as f32 / 255.0,
        ((color >> 8) & 0xFF) as f32 / 255.0,
        (color & 0xFF) as f32 / 255.0,
    ]
}

/// Neutral SDF for strokes: a rectangle so big the fragment shader fills every pixel.
const STROKE_SIZE: [f32; 2] = [10000.0, 10000.0];

// ---------------------------------------------------------------------------
// RectangleRenderer
// ---------------------------------------------------------------------------

pub struct RectangleRenderer {
    vertex_buffer: vk::Buffer,
    vertex_buffer_memory: vk::DeviceMemory,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    // CPU-side vertex accumulator
    pub vertices: Vec<RectVertex>,
}

impl RectangleRenderer {
    /// # Safety
    ///
    /// Every Vulkan handle passed in must be valid, and the device must outlive what this returns, until it is cleaned up.
    pub unsafe fn new(
        device: &ash::Device,
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        render_pass: vk::RenderPass,
    ) -> Result<Self, SiError> {
        unsafe {
            // ---- Vertex buffer (host-visible, host-coherent) -------------------
            let vb_size = (std::mem::size_of::<RectVertex>() * MAX_RECT_VERTICES) as vk::DeviceSize;
            let (vertex_buffer, vertex_buffer_memory) = render::create_buffer(
                device,
                instance,
                physical_device,
                vb_size,
                vk::BufferUsageFlags::VERTEX_BUFFER,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )?;

            // ---- Pipeline ------------------------------------------------------
            let vert_module = render::create_shader_module(device, shaders::RECTANGLE_VERT)?;
            let frag_module = render::create_shader_module(device, shaders::RECTANGLE_FRAG)?;

            let entry = std::ffi::CString::new("main").unwrap();
            let stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(vert_module)
                    .name(&entry),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(frag_module)
                    .name(&entry),
            ];

            let stride = std::mem::size_of::<RectVertex>() as u32;
            let binding_desc = vk::VertexInputBindingDescription::default()
                .binding(0)
                .stride(stride)
                .input_rate(vk::VertexInputRate::VERTEX);
            // Offsets: pos@0(8B), color@8(16B), cornerRadius@24(8B), rectSize@32(8B), local@40(8B)
            let attr_descs = [
                vk::VertexInputAttributeDescription::default()
                    .location(0)
                    .binding(0)
                    .format(vk::Format::R32G32_SFLOAT)
                    .offset(0),
                vk::VertexInputAttributeDescription::default()
                    .location(1)
                    .binding(0)
                    .format(vk::Format::R32G32B32A32_SFLOAT)
                    .offset(8),
                vk::VertexInputAttributeDescription::default()
                    .location(2)
                    .binding(0)
                    .format(vk::Format::R32G32_SFLOAT)
                    .offset(24),
                vk::VertexInputAttributeDescription::default()
                    .location(3)
                    .binding(0)
                    .format(vk::Format::R32G32_SFLOAT)
                    .offset(32),
                vk::VertexInputAttributeDescription::default()
                    .location(4)
                    .binding(0)
                    .format(vk::Format::R32G32_SFLOAT)
                    .offset(40),
            ];

            let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
                .vertex_binding_descriptions(std::slice::from_ref(&binding_desc))
                .vertex_attribute_descriptions(&attr_descs);

            let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_LIST);

            let viewport_state = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);

            let rasterizer = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .line_width(1.0)
                .cull_mode(vk::CullModeFlags::NONE)
                .front_face(vk::FrontFace::COUNTER_CLOCKWISE);

            let multisampling = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);

            let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(false)
                .depth_write_enable(false)
                .depth_compare_op(vk::CompareOp::ALWAYS);

            let blend_attachment = vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(
                    vk::ColorComponentFlags::R
                        | vk::ColorComponentFlags::G
                        | vk::ColorComponentFlags::B
                        | vk::ColorComponentFlags::A,
                )
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ZERO)
                .alpha_blend_op(vk::BlendOp::ADD);

            let blend_state = vk::PipelineColorBlendStateCreateInfo::default()
                .attachments(std::slice::from_ref(&blend_attachment));

            let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dynamic_state =
                vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

            // Push constant: screenWidth, screenHeight (vec2 in vertex shader)
            let push_range = vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX)
                .offset(0)
                .size(std::mem::size_of::<[f32; 2]>() as u32);

            let pl_info = vk::PipelineLayoutCreateInfo::default()
                .push_constant_ranges(std::slice::from_ref(&push_range));
            let pipeline_layout = device.create_pipeline_layout(&pl_info, None)?;

            let pipeline_info = vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vertex_input)
                .input_assembly_state(&input_assembly)
                .viewport_state(&viewport_state)
                .rasterization_state(&rasterizer)
                .multisample_state(&multisampling)
                .depth_stencil_state(&depth_stencil)
                .color_blend_state(&blend_state)
                .dynamic_state(&dynamic_state)
                .layout(pipeline_layout)
                .render_pass(render_pass)
                .subpass(0);

            let pipeline = device
                .create_graphics_pipelines(vk::PipelineCache::null(), &[pipeline_info], None)
                .map_err(|(_, e)| SiError::Vulkan(e))?[0];

            device.destroy_shader_module(vert_module, None);
            device.destroy_shader_module(frag_module, None);

            Ok(RectangleRenderer {
                vertex_buffer,
                vertex_buffer_memory,
                pipeline_layout,
                pipeline,
                vertices: Vec::with_capacity(128),
            })
        }
    }

    // ---- Frame helpers -----------------------------------------------------

    /// Reset vertex accumulator for new frame.
    pub fn begin_rect_rendering(&mut self) {
        self.vertices.clear();
    }

    /// Append a filled rectangle.
    pub fn prepare_rectangle(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: u32,
        corner_radius: f32,
    ) {
        self.prepare_rectangle_xf(
            x,
            y,
            width,
            height,
            color,
            corner_radius,
            glam::Affine2::IDENTITY,
        );
    }

    /// Append a filled rectangle moved, scaled or turned by `xf`, which maps screen
    /// pixels to screen pixels (so a turn about the box's centre includes the
    /// translation to and from it). The corner radius is cut in the box's own space.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_rectangle_xf(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: u32,
        corner_radius: f32,
        xf: glam::Affine2,
    ) {
        let max_r = (width.min(height) * 0.5).min(corner_radius);
        let corners = [
            [x, y],
            [x + width, y],
            [x + width, y + height],
            [x, y + height],
        ]
        .map(|p| xf.transform_point2(glam::Vec2::from(p)).to_array());
        let locals = [[0.0, 0.0], [width, 0.0], [width, height], [0.0, height]];
        self.push_quad(
            corners,
            locals,
            to_linear(color),
            [max_r, 0.0],
            [width, height],
        );
    }

    /// Push the two triangles of the quad `corners` (clockwise from the top left),
    /// whose own-space coordinates are `locals`.
    fn push_quad(
        &mut self,
        corners: [[f32; 2]; 4],
        locals: [[f32; 2]; 4],
        color: [f32; 4],
        corner_radius: [f32; 2],
        rect_size: [f32; 2],
    ) {
        if self.vertices.len() + 6 > MAX_RECT_VERTICES {
            warn_rect_overflow();
            return;
        }
        for i in [0, 1, 2, 0, 2, 3] {
            self.vertices.push(RectVertex {
                pos: corners[i],
                color,
                corner_radius,
                rect_size,
                local: locals[i],
            });
        }
    }

    /// Push a stroke quad: the SDF is neutral, so every pixel of it is filled.
    fn push_stroke(&mut self, corners: [[f32; 2]; 4], color: [f32; 4]) {
        // With the shape's origin at the screen's, a corner's own coordinate is its
        // screen position, which the huge neutral rectangle always contains.
        self.push_quad(corners, corners, color, [0.0, 0.0], STROKE_SIZE);
    }

    /// Append a checkmark (tick) shape — two stroke quads using the Heroicons check path.
    /// `x`, `y` is the top-left corner of the bounding box; `size` is width and height.
    /// Ports `prepareCheckmark()` from `checkmark.c`.
    pub fn prepare_checkmark(&mut self, x: f32, y: f32, size: f32, color: u32) {
        if self.vertices.len() + 12 > MAX_RECT_VERTICES {
            warn_rect_overflow();
            return;
        }
        let col = to_linear(color);

        // Scale from 24×24 Heroicons viewbox to actual size
        let s = size / 24.0;

        // Heroicons check path: M4.5 12.75l6 6 9-13.5
        let a = [x + 4.5 * s, y + 12.75 * s];
        let b = [x + 10.5 * s, y + 18.75 * s];
        let c = [x + 19.5 * s, y + 5.25 * s];
        let half = s;

        // Segment A→B (short downstroke), then B→C (long upstroke).
        for (p, q) in [(a, b), (b, c)] {
            if let Some(corners) = stroke_corners(p, q, half) {
                self.push_stroke(corners, col);
            }
        }
    }

    /// Append a straight stroke (thick line segment) from `(x0, y0)` to
    /// `(x1, y1)`. Uses the same perpendicular-offset quad technique as
    /// [`prepare_checkmark`], so arbitrary diagonals render correctly (the
    /// axis-aligned `prepare_rectangle` can't). Used to draw the custom titlebar
    /// control icons as strokes.
    pub fn prepare_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, color: u32) {
        if let Some(corners) = stroke_corners([x0, y0], [x1, y1], thickness * 0.5) {
            self.push_stroke(corners, to_linear(color));
        }
    }

    /// How many vertices this frame has, for [`crate::render::begin_layer`].
    pub fn vertex_count(&self) -> usize {
        self.vertices.len()
    }

    /// Copy this frame's vertices to the GPU. Returns how many there are.
    ///
    /// # Safety
    ///
    /// No command buffer that the GPU is still executing may be drawing from this buffer.
    pub unsafe fn upload(&self, device: &ash::Device) -> usize {
        unsafe {
            if self.vertices.is_empty() {
                return 0;
            }
            let upload_size =
                (std::mem::size_of::<RectVertex>() * self.vertices.len()) as vk::DeviceSize;
            let ptr = device
                .map_memory(
                    self.vertex_buffer_memory,
                    0,
                    upload_size,
                    vk::MemoryMapFlags::empty(),
                )
                .unwrap() as *mut RectVertex;
            std::ptr::copy_nonoverlapping(self.vertices.as_ptr(), ptr, self.vertices.len());
            device.unmap_memory(self.vertex_buffer_memory);
            self.vertices.len()
        }
    }

    /// Draw the uploaded vertices in `range`.
    ///
    /// # Safety
    ///
    /// `command_buffer` must be recording, inside the render pass this was made for, and
    /// [`Self::upload`] must have been called for this frame.
    pub unsafe fn draw_range(
        &self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        extent: vk::Extent2D,
        range: std::ops::Range<usize>,
    ) {
        unsafe {
            if range.is_empty() {
                return;
            }
            let screen = [extent.width as f32, extent.height as f32];
            device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            device.cmd_push_constants(
                cb,
                self.pipeline_layout,
                vk::ShaderStageFlags::VERTEX,
                0,
                std::slice::from_raw_parts(screen.as_ptr() as *const u8, 8),
            );
            device.cmd_bind_vertex_buffers(cb, 0, &[self.vertex_buffer], &[0]);
            device.cmd_draw(cb, range.len() as u32, 1, range.start as u32, 0);
        }
    }

    // ---- Cleanup -----------------------------------------------------------

    /// # Safety
    ///
    /// The GPU must be finished with everything this drew (wait for the device to go idle first), and it must not be used afterwards.
    pub unsafe fn cleanup(&self, device: &ash::Device) {
        unsafe {
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_buffer(self.vertex_buffer, None);
            device.free_memory(self.vertex_buffer_memory, None);
        }
    }
}

/// The quad of a stroke from `p` to `q`, `half` thick on each side, or `None` for a
/// segment of no length.
fn stroke_corners(p: [f32; 2], q: [f32; 2], half: f32) -> Option<[[f32; 2]; 4]> {
    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
    let len = (dx * dx + dy * dy).sqrt();
    if len <= f32::EPSILON {
        return None;
    }
    let (nx, ny) = (-dy / len * half, dx / len * half);
    Some([
        [p[0] + nx, p[1] + ny],
        [p[0] - nx, p[1] - ny],
        [q[0] - nx, q[1] - ny],
        [q[0] + nx, q[1] + ny],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_reads_each_byte() {
        assert_eq!(rgba(0xFF_00_80_40), [1.0, 0.0, 128.0 / 255.0, 64.0 / 255.0]);
    }

    #[test]
    fn a_stroke_is_as_thick_as_asked_across_its_length() {
        let c = stroke_corners([0.0, 0.0], [10.0, 0.0], 1.5).unwrap();
        assert_eq!(c, [[0.0, 1.5], [0.0, -1.5], [10.0, -1.5], [10.0, 1.5]]);
        assert!(stroke_corners([3.0, 3.0], [3.0, 3.0], 1.0).is_none());
    }
}
