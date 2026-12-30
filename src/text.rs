//! Font rendering — FreeType glyph atlas + Vulkan text pipeline.
//!
//! Mirrors `text.c` / `text.h` from the C source.  Uses the raw `freetype`
//! crate (servo-style low-level bindings) exactly as the C code uses FreeType.

use crate::app_state::{MAX_FRAMES_IN_FLIGHT, SiError};
use crate::fonts;
use crate::render;
use crate::shaders;
use ash::vk;
use freetype::freetype as ft;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

// FONT_ATLAS_SIZE is no longer a fixed constant — it scales with effective DPI in FontRenderer::new.
/// The most text vertices one frame draws, six per glyph: about 349,000 glyphs.
/// Glyphs past it are dropped. An 8K screen (7680×4320) filled with unscaled
/// 8×16 px glyphs holds 259,200, so this covers it. The buffers only reach this
/// size on a frame that needs it.
pub const MAX_TEXT_VERTICES: usize = 2_097_152;
/// What each text vertex buffer starts at, 2 MiB: about 10,900 glyphs, more than
/// a full 1080p screen of list text. A frame that needs more grows the buffer
/// ([`grown_vertex_capacity`]). Allocating the maximum up front cost 32 MiB of
/// host-visible memory per buffer when it was 1,048,576, and there are two
/// (plain and colour glyphs), almost all of it never written.
const INITIAL_TEXT_VERTICES: usize = 65_536;
/// Blank texels between neighbouring glyphs in an atlas, across and down.
const ATLAS_GLYPH_GAP: i32 = 1;
pub const FONT_SIZE_PT: f32 = 12.0;
pub const TEXT_PADDING: f32 = 4.0;
/// How many space widths a tab advances. A fixed width, not tab stops: a tab
/// mostly shows up as indentation at the start of a line.
pub const TAB_WIDTH_SPACES: f32 = 4.0;

/// Glyphs warmed into the atlas at startup so the common case (ASCII) is
/// resident on the very first frame and never needs a mid-frame re-upload.
const WARMUP_RANGE: std::ops::Range<u32> = 32..127;

/// Whether this build can actually rasterise the embedded colour emoji face.
///
/// NotoColorEmoji stores its strikes as PNG bitmaps, so FreeType only decodes
/// them when it was compiled with `FT_CONFIG_OPTION_USE_PNG`. freetype-sys
/// links the system FreeType when pkg-config reports
/// `freetype2 >= 24.3.18`, and otherwise falls back to a vendored build with
/// PNG support switched off, in which case every emoji silently disappears.
///
/// This is what `--check` reports. It exists because the failure is invisible
/// at runtime and, on Windows, cannot be caught by a test:
/// `.cargo/config.toml` sets a `runner` that makes `cargo test` unrunnable
/// there, so the shipped binary reporting on itself is the only signal.
pub fn color_emoji_supported() -> bool {
    unsafe {
        let mut lib: ft::FT_Library = std::ptr::null_mut();
        if ft::FT_Init_FreeType(&mut lib) != 0 {
            return false;
        }
        let mut face: ft::FT_Face = std::ptr::null_mut();
        if new_memory_face(lib, fonts::COLOR_EMOJI, &mut face) != 0 {
            ft::FT_Done_FreeType(lib);
            return false;
        }

        // U+1F600 grinning face, the same glyph the unit test uses.
        let ok = (*face).num_fixed_sizes >= 1
            && ft::FT_Select_Size(face, 0) == 0
            && ft::FT_Load_Char(
                face,
                0x1F600 as ft::FT_ULong,
                (ft::FT_LOAD_RENDER | ft::FT_LOAD_COLOR) as ft::FT_Int32,
            ) == 0
            && {
                let bmp = &(*(*face).glyph).bitmap;
                // A FreeType without PNG support returns a zero-sized bitmap
                // rather than an error, which is exactly why this is easy to
                // ship broken.
                bmp.width > 0 && bmp.rows > 0 && !bmp.buffer.is_null()
            };

        ft::FT_Done_Face(face);
        ft::FT_Done_FreeType(lib);
        ok
    }
}

/// Open a FreeType face over an embedded font, returning FreeType's own error
/// code so call sites read the same as the `FT_New_Face` calls they replaced.
///
/// # Safety
///
/// `bytes` must outlive the resulting face. Every caller passes `'static`
/// data from [`crate::fonts`], which satisfies that unconditionally.
unsafe fn new_memory_face(
    library: ft::FT_Library,
    bytes: &'static [u8],
    face: *mut ft::FT_Face,
) -> ft::FT_Error {
    unsafe { ft::FT_New_Memory_Face(library, bytes.as_ptr(), bytes.len() as ft::FT_Long, 0, face) }
}

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct GlyphInfo {
    pub size: [f32; 2],    // bitmap width, height
    pub bearing: [f32; 2], // bitmap_left, bitmap_top
    pub advance: f32,      // horizontal advance (pixels at atlas size)
    pub uv_min: [f32; 2],
    pub uv_max: [f32; 2],
    // True when the glyph lives in the RGBA color atlas (emoji) rather than the
    // R8 coverage atlas. Color glyphs are drawn by a separate pipeline.
    pub is_color: bool,
}

impl Default for GlyphInfo {
    fn default() -> Self {
        GlyphInfo {
            size: [0.0; 2],
            bearing: [0.0; 2],
            advance: 0.0,
            uv_min: [0.0; 2],
            uv_max: [0.0; 2],
            is_color: false,
        }
    }
}

/// Per-vertex data for the text pipeline.
/// Layout must match `shaders/text.vert` attributes: pos(vec3), texCoord(vec2), color(vec3).
#[repr(C)]
pub struct TextVertex {
    pub pos: [f32; 3],
    pub tex_coord: [f32; 2],
    /// RGB and opacity. Colour glyphs (emoji) keep their own colours and take only
    /// the opacity.
    pub color: [f32; 4],
}

/// The capacity a text vertex buffer of `current` vertices grows to so that a
/// frame of `needed` fits: the next power of two, at most [`MAX_TEXT_VERTICES`].
/// `None` when it fits already, or is as big as it gets.
fn grown_vertex_capacity(current: usize, needed: usize) -> Option<usize> {
    if needed <= current {
        return None;
    }
    let grown = needed.next_power_of_two().min(MAX_TEXT_VERTICES);
    (grown > current).then_some(grown)
}

/// A host-visible vertex buffer for text, sized for the text drawn so far: it
/// starts at [`INITIAL_TEXT_VERTICES`] and doubles when a frame needs more
/// ([`FontRenderer::reserve_vertex_buffers`]).
struct TextVertexBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    /// In vertices.
    capacity: usize,
}

impl TextVertexBuffer {
    unsafe fn new(
        device: &ash::Device,
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        capacity: usize,
    ) -> Result<Self, SiError> {
        let size = (std::mem::size_of::<TextVertex>() * capacity) as vk::DeviceSize;
        let (buffer, memory) = unsafe {
            render::create_buffer(
                device,
                instance,
                physical_device,
                size,
                vk::BufferUsageFlags::VERTEX_BUFFER,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )?
        };
        Ok(Self {
            buffer,
            memory,
            capacity,
        })
    }

    #[cfg(test)]
    fn null() -> Self {
        Self {
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            capacity: 0,
        }
    }

    /// Replace this buffer with one of `capacity` vertices. On failure the old
    /// one stays, and [`Self::upload`] draws what fits in it.
    ///
    /// # Safety
    ///
    /// The GPU must be finished with this buffer (wait for the device to go idle).
    unsafe fn grow(
        &mut self,
        device: &ash::Device,
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        capacity: usize,
    ) -> Result<(), SiError> {
        unsafe {
            let grown = Self::new(device, instance, physical_device, capacity)?;
            self.destroy(device);
            *self = grown;
        }
        Ok(())
    }

    /// Copy as many whole glyphs of `vertices` as fit, and return how many
    /// vertices that was.
    unsafe fn upload(&self, device: &ash::Device, vertices: &[TextVertex]) -> u32 {
        let fits = vertices.len().min(self.capacity);
        let count = fits - fits % 6;
        if count == 0 {
            return 0;
        }
        unsafe {
            let size = (std::mem::size_of::<TextVertex>() * count) as vk::DeviceSize;
            let ptr = device
                .map_memory(self.memory, 0, size, vk::MemoryMapFlags::empty())
                .unwrap() as *mut TextVertex;
            std::ptr::copy_nonoverlapping(vertices.as_ptr(), ptr, count);
            device.unmap_memory(self.memory);
        }
        count as u32
    }

    unsafe fn destroy(&self, device: &ash::Device) {
        unsafe {
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

/// RGBA color-glyph (emoji) atlas + its dedicated pipeline. Present only when a
/// color font loaded successfully; absent in tests and on fonts without one.
/// Mirrors the monochrome atlas but stores premultiplied RGBA bitmaps and draws
/// them with the `text_color` pipeline (per-vertex color ignored).
struct ColorAtlas {
    // Color face, sized once to its fixed bitmap strike via `FT_Select_Size`.
    face: ft::FT_Face,
    // Maps the fixed strike's pixels into the monochrome raster space so emoji
    // size/advance compose with the same `* scale` math as text glyphs.
    strike_scale: f32,
    glyphs: RefCell<HashMap<u32, GlyphInfo>>,
    atlas_size: u32,
    atlas_data: RefCell<Vec<u8>>, // RGBA8, premultiplied alpha
    pen_x: Cell<i32>,
    pen_y: Cell<i32>,
    row_height: Cell<i32>,
    dirty: Cell<bool>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    sampler: vk::Sampler,
    staging_buffer: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    descriptor_pool: vk::DescriptorPool,
    descriptor_sets: Vec<vk::DescriptorSet>,
    pipeline: vk::Pipeline,
    vertex_buffer: TextVertexBuffer,
}

/// What a single-line input field actually shows, from
/// [`FontRenderer::caret_window`]. A field narrower than its value elides from
/// the front, so the caret and any selection rects have to be placed against
/// the same window the text was drawn from.
pub struct CaretWindow {
    /// Text to draw for the field, including any ellipsis.
    pub text: String,
    /// Byte offset in the source string where the window starts.
    pub start: usize,
    /// Pixel offset, within `text`, at which the source slice begins — past a
    /// leading ellipsis, or zero when there is none.
    pub text_dx: f32,
    /// Pixel offset of the caret within `text`.
    pub caret_dx: f32,
}

// ---------------------------------------------------------------------------
// FontRenderer
// ---------------------------------------------------------------------------

pub struct FontRenderer {
    // ---- FreeType state (raw pointers — single-threaded use only) ----------
    ft_library: ft::FT_Library,
    // Primary face first, then the fallback faces (in `FALLBACK_FONTS` order).
    // A glyph is rasterized from the first face that contains its codepoint.
    faces: Vec<ft::FT_Face>,
    /// The bold of the primary face, null if it failed to parse.
    bold_face: ft::FT_Face,
    /// Whether text is being drawn bold right now, see [`FontRenderer::set_bold`].
    bold: Cell<bool>,
    /// Whether text is being drawn slanted, see [`FontRenderer::set_italic`].
    italic: Cell<bool>,
    /// Faces of the computer's fonts a canvas's styled text asked for, loaded once
    /// each. Slot `n` is entry `n - 1`. See [`FontRenderer::styled_face`].
    styled_faces: RefCell<Vec<StyledFace>>,
    /// Which slot each (family, bold, italic) got.
    styled_slots: RefCell<HashMap<(String, bool, bool), u8>>,
    /// The styled face text is drawn in right now, `0` for none. See
    /// [`FontRenderer::set_styled`].
    styled: Cell<u8>,

    // ---- Glyph metrics and atlas -------------------------------------------
    // Codepoint -> glyph, populated lazily by `ensure_glyph`. Interior-mutable
    // so the measurement/layout API can stay `&self` while still rasterizing
    // on demand.
    glyphs: RefCell<HashMap<u32, GlyphInfo>>,
    // Codepoints no face provides (or that overflowed the atlas). Cached so a
    // repeated unsupported character isn't rescanned across every face/frame.
    missing: RefCell<std::collections::HashSet<u32>>,
    pub line_height: f32,
    pub ascender: f32,
    pub descender: f32,
    pub dpi: f32,

    // ---- Dynamic atlas (CPU-resident mirror + shelf packer) ----------------
    atlas_size: u32,
    atlas_data: RefCell<Vec<u8>>,
    pen_x: Cell<i32>,
    pen_y: Cell<i32>,
    row_height: Cell<i32>,
    // Set when a glyph is added; cleared by `flush_atlas` after re-upload.
    dirty: Cell<bool>,

    // ---- Vulkan atlas resources ---------------------------------------------
    font_atlas_image: vk::Image,
    font_atlas_memory: vk::DeviceMemory,
    pub font_atlas_view: vk::ImageView,
    pub font_atlas_sampler: vk::Sampler,
    // Persistent host-visible staging buffer reused by every `flush_atlas`.
    atlas_staging_buffer: vk::Buffer,
    atlas_staging_memory: vk::DeviceMemory,

    // ---- Vertex buffer (host-visible, host-coherent, grown on demand) ------
    vertex_buffer: TextVertexBuffer,

    // ---- Descriptors -------------------------------------------------------
    descriptor_set_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    descriptor_sets: Vec<vk::DescriptorSet>,

    // ---- Pipeline ----------------------------------------------------------
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,

    // ---- CPU-side vertex accumulator ---------------------------------------
    pub vertices: Vec<TextVertex>,

    // ---- Color-glyph (emoji) atlas + its own vertex accumulator ------------
    color: Option<ColorAtlas>,
    color_vertices: Vec<TextVertex>,
}

// Safety: FontRenderer is only used from the main thread; raw FT pointers are opaque handles.
unsafe impl Send for FontRenderer {}

/// Set in a glyph-cache key for a bold glyph, above every Unicode code point.
const BOLD_GLYPH: u32 = 1 << 24;

/// Set in a glyph-cache key for a slanted glyph. Still above every code point
/// (U+10FFFF needs 21 bits) and below [`BOLD_GLYPH`].
const ITALIC_GLYPH: u32 = 1 << 23;

/// Where a styled face's slot goes in a glyph-cache key, above [`BOLD_GLYPH`].
const STYLED_SHIFT: u32 = 25;

/// The point size styled faces are rasterized at, at the renderer's DPI: 32 pixels
/// an em at 96 DPI, more than a page's text takes on screen (body text about 13,
/// a title about 30). The atlas is shared and does not grow, and the app's own
/// ASCII, regular and bold at 64 points, already fills over half of it, so a
/// smaller raster is what lets a page in three faces fit beside it. Their metrics
/// are scaled up by [`STYLED_FACTOR`], so a styled glyph draws at the same `scale`
/// as any.
const STYLED_RASTER_PT: u32 = 24;
const STYLED_FACTOR: f32 = 64.0 / STYLED_RASTER_PT as f32;

/// The most styled faces one renderer loads. A canvas asking for more draws the
/// rest in the app's font.
const MAX_STYLED_FACES: usize = 127;

/// A face a canvas's styled text is drawn in, with the file it reads from.
struct StyledFace {
    face: ft::FT_Face,
    /// FreeType reads the face from these bytes for as long as it lives.
    _bytes: std::sync::Arc<[u8]>,
    /// Where an underline goes below the baseline and how thick it is, as a share
    /// of the em.
    underline: (f32, f32),
}

/// How far to lower a glyph from the icon face, the last of `faces`, in pixels.
///
/// Bootstrap Icons centres its glyphs on the middle of the em box, far above the
/// middle of a letter. Its own stylesheet's `vertical-align: -.125em` is not enough
/// here: that still leaves a dash above the middle of a capital. This lands the
/// glyphs between the middle of a lowercase letter and of a capital, so an icon
/// reads as centred on whichever letter follows it. Text faces need nothing.
///
/// # Safety
/// `face` must be a live face with a size set.
unsafe fn icon_drop(faces: &[ft::FT_Face], face: ft::FT_Face) -> f32 {
    // Two or more: on its own, as when drawing bold, the face is not the icon face.
    if faces.len() < 2 || faces.last() != Some(&face) {
        return 0.0;
    }
    unsafe { (*(*face).size).metrics.y_ppem as f32 * 0.2 }
}

/// Rasterize codepoint `cp` from the first face in `faces` that contains it,
/// pack it into the shelf described by (`pen_x`, `pen_y`, `row_height`), blit
/// its coverage bitmap into `atlas_data`, and return its metrics + UVs. Returns
/// `None` if no face provides the codepoint or the atlas is full. Shared by the
/// startup warmup loop and the on-demand `ensure_glyph` path.
unsafe fn rasterize_glyph(
    faces: &[ft::FT_Face],
    atlas_data: &mut [u8],
    atlas_size: u32,
    pen_x: &mut i32,
    pen_y: &mut i32,
    row_height: &mut i32,
    cp: u32,
) -> Option<GlyphInfo> {
    unsafe {
        rasterize_glyph_as(
            faces, atlas_data, atlas_size, pen_x, pen_y, row_height, cp, false,
        )
    }
}

unsafe extern "C" {
    /// In FreeType's `ftsynth`, which the bundled build compiles, but missing from
    /// the `freetype` crate's bindings.
    fn FT_GlyphSlot_Oblique(slot: ft::FT_GlyphSlot);
}

/// [`rasterize_glyph`], slanted as italic when `oblique`: the app's fonts have no
/// italic face, so FreeType leans the outline (`FT_GlyphSlot_Oblique`) before it
/// is drawn. The advance stays the same, so nothing wraps differently.
#[allow(clippy::too_many_arguments)]
unsafe fn rasterize_glyph_as(
    faces: &[ft::FT_Face],
    atlas_data: &mut [u8],
    atlas_size: u32,
    pen_x: &mut i32,
    pen_y: &mut i32,
    row_height: &mut i32,
    cp: u32,
    oblique: bool,
) -> Option<GlyphInfo> {
    unsafe {
        let face = faces
            .iter()
            .copied()
            .find(|&f| !f.is_null() && ft::FT_Get_Char_Index(f, cp as ft::FT_ULong) != 0)?;
        if oblique {
            if ft::FT_Load_Char(
                face,
                cp as ft::FT_ULong,
                ft::FT_LOAD_DEFAULT as ft::FT_Int32,
            ) != 0
            {
                return None;
            }
            FT_GlyphSlot_Oblique((*face).glyph);
            if ft::FT_Render_Glyph((*face).glyph, ft::FT_Render_Mode_::FT_RENDER_MODE_NORMAL) != 0 {
                return None;
            }
        } else if ft::FT_Load_Char(face, cp as ft::FT_ULong, ft::FT_LOAD_RENDER as ft::FT_Int32)
            != 0
        {
            return None;
        }
        let slot = (*face).glyph;
        let bmp = &(*slot).bitmap;
        let bw = bmp.width as i32;
        let bh = bmp.rows as i32;
        let asz = atlas_size as i32;

        // Advance to a new shelf row when the glyph would overrun the right edge.
        // A blank texel row and column separate glyphs, since linear filtering
        // reads half a texel past a glyph's edge whenever it is drawn at a
        // fractional scale or offset (font scale 1.25, the icon face's drop). With
        // no gap below a shelf, a glyph in the next one showed the bottom row of
        // the glyph above it as a dash along its top.
        if *pen_x + bw >= asz {
            *pen_x = 0;
            *pen_y += *row_height + ATLAS_GLYPH_GAP;
            *row_height = 0;
        }
        if *pen_y + bh > asz {
            eprintln!(
                "text.rs: glyph atlas overflow for cp {cp:#x} at pen_y={}, atlas_size={atlas_size}",
                *pen_y
            );
            return None;
        }

        if !bmp.buffer.is_null() && bw > 0 && bh > 0 {
            let stride = atlas_size as usize;
            for row in 0..bh {
                for col in 0..bw {
                    let x = *pen_x + col;
                    let y = *pen_y + row;
                    if x < asz && y < asz {
                        atlas_data[(y as usize) * stride + (x as usize)] =
                            *bmp.buffer.add((row * bw + col) as usize);
                    }
                }
            }
        }

        let gi = GlyphInfo {
            size: [bw as f32, bh as f32],
            bearing: [
                (*slot).bitmap_left as f32,
                (*slot).bitmap_top as f32 - icon_drop(faces, face),
            ],
            advance: ((*slot).advance.x >> 6) as f32,
            uv_min: [
                *pen_x as f32 / atlas_size as f32,
                *pen_y as f32 / atlas_size as f32,
            ],
            uv_max: [
                (*pen_x + bw) as f32 / atlas_size as f32,
                (*pen_y + bh) as f32 / atlas_size as f32,
            ],
            is_color: false,
        };

        *pen_x += bw + ATLAS_GLYPH_GAP;
        if bh > *row_height {
            *row_height = bh;
        }
        Some(gi)
    }
}

/// A glyph rasterized at [`STYLED_RASTER_PT`], measured as if at the app font's
/// 64 points. Its advance is `linear_advance`, FreeType's 16.16 pixels before
/// hinting rounds it, so a line is as wide as the provider measured it.
fn styled_metrics(g: GlyphInfo, linear_advance: ft::FT_Fixed) -> GlyphInfo {
    GlyphInfo {
        size: g.size.map(|v| v * STYLED_FACTOR),
        bearing: g.bearing.map(|v| v * STYLED_FACTOR),
        advance: linear_advance as f32 / 65536.0 * STYLED_FACTOR,
        ..g
    }
}

/// Where the next glyph goes in the atlas.
struct AtlasPen<'a> {
    pen_x: &'a mut i32,
    pen_y: &'a mut i32,
    row_height: &'a mut i32,
}

/// What [`ColorAtlas::new`] needs.
struct ColorAtlasSetup<'a> {
    device: &'a ash::Device,
    instance: &'a ash::Instance,
    physical_device: vk::PhysicalDevice,
    command_pool: vk::CommandPool,
    graphics_queue: vk::Queue,
    render_pass: vk::RenderPass,
    descriptor_set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    ft_library: ft::FT_Library,
    atlas_size: u32,
    raster_em_px: f32,
}

/// Rasterize color glyph `cp` (emoji) into the RGBA `atlas_data`, converting
/// FreeType's premultiplied BGRA to RGBA premultiplied in linear light. Metrics are scaled by
/// `strike_scale` into the monochrome raster space so emoji compose with the
/// same `* scale` math as text. Returns `None` if the face lacks the glyph,
/// has no bitmap, or the atlas is full.
unsafe fn rasterize_color_glyph(
    face: ft::FT_Face,
    strike_scale: f32,
    atlas_data: &mut [u8],
    atlas_size: u32,
    AtlasPen {
        pen_x,
        pen_y,
        row_height,
    }: AtlasPen,
    cp: u32,
) -> Option<GlyphInfo> {
    unsafe {
        if ft::FT_Get_Char_Index(face, cp as ft::FT_ULong) == 0 {
            return None;
        }
        let flags = (ft::FT_LOAD_RENDER | ft::FT_LOAD_COLOR) as ft::FT_Int32;
        if ft::FT_Load_Char(face, cp as ft::FT_ULong, flags) != 0 {
            return None;
        }
        let slot = (*face).glyph;
        let bmp = &(*slot).bitmap;
        let bw = bmp.width as i32;
        let bh = bmp.rows as i32;
        let asz = atlas_size as i32;
        if bw <= 0 || bh <= 0 || bmp.buffer.is_null() {
            return None;
        }

        // Gaps as in the monochrome atlas, for the same reason.
        if *pen_x + bw >= asz {
            *pen_x = 0;
            *pen_y += *row_height + ATLAS_GLYPH_GAP;
            *row_height = 0;
        }
        if *pen_y + bh > asz {
            eprintln!(
                "text.rs: color atlas overflow for cp {cp:#x} at pen_y={}, atlas_size={atlas_size}",
                *pen_y
            );
            return None;
        }

        let stride = atlas_size as usize * 4;
        let pitch = bmp.pitch; // bytes per source row; negative if bottom-up
        for row in 0..bh {
            // Map dest row to source row honoring pitch direction.
            let src_row = if pitch >= 0 { row } else { bh - 1 - row };
            let src_base = (src_row * pitch.abs()) as usize;
            for col in 0..bw {
                let src = bmp.buffer.add(src_base + (col * 4) as usize);
                let (b, g, r, a) = (*src, *src.add(1), *src.add(2), *src.add(3));
                let di = (*pen_y + row) as usize * stride + (*pen_x + col) as usize * 4;
                atlas_data[di..di + 4]
                    .copy_from_slice(&crate::color::premultiply_in_linear([r, g, b, a]));
            }
        }

        let gi = GlyphInfo {
            size: [bw as f32 * strike_scale, bh as f32 * strike_scale],
            bearing: [
                (*slot).bitmap_left as f32 * strike_scale,
                (*slot).bitmap_top as f32 * strike_scale,
            ],
            advance: ((*slot).advance.x >> 6) as f32 * strike_scale,
            uv_min: [
                *pen_x as f32 / atlas_size as f32,
                *pen_y as f32 / atlas_size as f32,
            ],
            uv_max: [
                (*pen_x + bw) as f32 / atlas_size as f32,
                (*pen_y + bh) as f32 / atlas_size as f32,
            ],
            is_color: true,
        };

        *pen_x += bw + ATLAS_GLYPH_GAP;
        if bh > *row_height {
            *row_height = bh;
        }
        Some(gi)
    }
}

impl ColorAtlas {
    /// Build the color atlas + pipeline from the bundled emoji font. Returns
    /// `None` (emoji disabled, text still works) if the font is missing or any
    /// resource fails. Reuses the text descriptor-set layout and pipeline
    /// layout; only the fragment shader and blend differ.
    unsafe fn new(
        ColorAtlasSetup {
            device,
            instance,
            physical_device,
            command_pool,
            graphics_queue,
            render_pass,
            descriptor_set_layout,
            pipeline_layout,
            ft_library,
            atlas_size,
            raster_em_px,
        }: ColorAtlasSetup,
    ) -> Option<ColorAtlas> {
        unsafe {
            let mut face: ft::FT_Face = std::ptr::null_mut();
            if new_memory_face(ft_library, fonts::COLOR_EMOJI, &mut face) != 0 {
                eprintln!("text.rs: embedded color emoji font could not be parsed; emoji disabled");
                return None;
            }
            // Bitmap-only color fonts have fixed strikes; pick the first.
            if (*face).num_fixed_sizes < 1 || ft::FT_Select_Size(face, 0) != 0 {
                eprintln!("text.rs: color emoji font has no usable strike; emoji disabled");
                ft::FT_Done_Face(face);
                return None;
            }
            let strike_ppem = (*(*face).size).metrics.y_ppem as f32;
            let strike_scale = if strike_ppem > 0.0 {
                raster_em_px / strike_ppem
            } else {
                1.0
            };

            let atlas_bytes = (atlas_size as usize * atlas_size as usize * 4) as vk::DeviceSize;
            let atlas_data = vec![0u8; atlas_bytes as usize];

            let (staging_buffer, staging_memory) = render::create_buffer(
                device,
                instance,
                physical_device,
                atlas_bytes,
                vk::BufferUsageFlags::TRANSFER_SRC,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )
            .ok()?;
            {
                let ptr = device
                    .map_memory(staging_memory, 0, atlas_bytes, vk::MemoryMapFlags::empty())
                    .ok()? as *mut u8;
                std::ptr::copy_nonoverlapping(atlas_data.as_ptr(), ptr, atlas_bytes as usize);
                device.unmap_memory(staging_memory);
            }

            let (image, memory) = render::create_image_helper(
                device,
                instance,
                physical_device,
                crate::render::ImageSpec {
                    width: atlas_size,
                    height: atlas_size,
                    format: vk::Format::R8G8B8A8_SRGB,
                    tiling: vk::ImageTiling::OPTIMAL,
                    usage: vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
                    properties: vk::MemoryPropertyFlags::DEVICE_LOCAL,
                },
            )
            .ok()?;
            render::transition_image_layout(
                device,
                command_pool,
                graphics_queue,
                image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            );
            render::copy_buffer_to_image(
                device,
                command_pool,
                graphics_queue,
                staging_buffer,
                image,
                atlas_size,
                atlas_size,
            );
            render::transition_image_layout(
                device,
                command_pool,
                graphics_queue,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );

            let view_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(vk::Format::R8G8B8A8_SRGB)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .base_mip_level(0)
                        .level_count(1)
                        .base_array_layer(0)
                        .layer_count(1),
                );
            let view = device.create_image_view(&view_info, None).ok()?;

            let sampler_info = vk::SamplerCreateInfo::default()
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR)
                .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .border_color(vk::BorderColor::INT_OPAQUE_BLACK)
                .unnormalized_coordinates(false)
                .mipmap_mode(vk::SamplerMipmapMode::LINEAR);
            let sampler = device.create_sampler(&sampler_info, None).ok()?;

            // Descriptor pool + sets bound to the color atlas.
            let pool_size = vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_FRAMES_IN_FLIGHT as u32);
            let pool_info = vk::DescriptorPoolCreateInfo::default()
                .pool_sizes(std::slice::from_ref(&pool_size))
                .max_sets(MAX_FRAMES_IN_FLIGHT as u32);
            let descriptor_pool = device.create_descriptor_pool(&pool_info, None).ok()?;
            let layouts: Vec<vk::DescriptorSetLayout> =
                vec![descriptor_set_layout; MAX_FRAMES_IN_FLIGHT];
            let alloc_info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(descriptor_pool)
                .set_layouts(&layouts);
            let descriptor_sets = device.allocate_descriptor_sets(&alloc_info).ok()?;
            let image_info = vk::DescriptorImageInfo::default()
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image_view(view)
                .sampler(sampler);
            for &ds in &descriptor_sets {
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(std::slice::from_ref(&image_info));
                device.update_descriptor_sets(&[write], &[]);
            }

            // Color pipeline: same vertex format as text, premultiplied-alpha blend.
            let pipeline = build_color_pipeline(device, render_pass, pipeline_layout).ok()?;

            // Color vertex buffer, grown like the text buffer.
            let vertex_buffer =
                TextVertexBuffer::new(device, instance, physical_device, INITIAL_TEXT_VERTICES)
                    .ok()?;

            Some(ColorAtlas {
                face,
                strike_scale,
                glyphs: RefCell::new(HashMap::new()),
                atlas_size,
                atlas_data: RefCell::new(atlas_data),
                pen_x: Cell::new(0),
                pen_y: Cell::new(0),
                row_height: Cell::new(0),
                dirty: Cell::new(false),
                image,
                memory,
                view,
                sampler,
                staging_buffer,
                staging_memory,
                descriptor_pool,
                descriptor_sets,
                pipeline,
                vertex_buffer,
            })
        }
    }

    /// Return `cp`'s color glyph, rasterizing it on first use.
    fn ensure(&self, cp: u32) -> Option<GlyphInfo> {
        if let Some(g) = self.glyphs.borrow().get(&cp).copied() {
            return Some(g);
        }
        let mut px = self.pen_x.get();
        let mut py = self.pen_y.get();
        let mut rh = self.row_height.get();
        let result = {
            let mut data = self.atlas_data.borrow_mut();
            unsafe {
                rasterize_color_glyph(
                    self.face,
                    self.strike_scale,
                    &mut data,
                    self.atlas_size,
                    AtlasPen {
                        pen_x: &mut px,
                        pen_y: &mut py,
                        row_height: &mut rh,
                    },
                    cp,
                )
            }
        };
        self.pen_x.set(px);
        self.pen_y.set(py);
        self.row_height.set(rh);
        if let Some(g) = result {
            self.dirty.set(true);
            self.glyphs.borrow_mut().insert(cp, g);
        }
        result
    }

    /// Re-upload the RGBA atlas if dirty (see `FontRenderer::flush_atlas`).
    unsafe fn flush(&self, device: &ash::Device, command_pool: vk::CommandPool, queue: vk::Queue) {
        unsafe {
            if !self.dirty.get() {
                return;
            }
            let atlas_bytes =
                (self.atlas_size as usize * self.atlas_size as usize * 4) as vk::DeviceSize;
            {
                let data = self.atlas_data.borrow();
                let ptr = device
                    .map_memory(
                        self.staging_memory,
                        0,
                        atlas_bytes,
                        vk::MemoryMapFlags::empty(),
                    )
                    .unwrap() as *mut u8;
                std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, atlas_bytes as usize);
                device.unmap_memory(self.staging_memory);
            }
            render::transition_image_layout(
                device,
                command_pool,
                queue,
                self.image,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            );
            render::copy_buffer_to_image(
                device,
                command_pool,
                queue,
                self.staging_buffer,
                self.image,
                self.atlas_size,
                self.atlas_size,
            );
            render::transition_image_layout(
                device,
                command_pool,
                queue,
                self.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
            self.dirty.set(false);
        }
    }

    unsafe fn destroy(&self, device: &ash::Device) {
        unsafe {
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_descriptor_pool(self.descriptor_pool, None);
            self.vertex_buffer.destroy(device);
            device.destroy_sampler(self.sampler, None);
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            device.free_memory(self.memory, None);
            device.destroy_buffer(self.staging_buffer, None);
            device.free_memory(self.staging_memory, None);
            ft::FT_Done_Face(self.face);
        }
    }
}

/// Build the color-glyph pipeline: identical to the text pipeline except for
/// the fragment shader and a premultiplied-alpha blend (emoji texels are
/// premultiplied).
unsafe fn build_color_pipeline(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    pipeline_layout: vk::PipelineLayout,
) -> Result<vk::Pipeline, SiError> {
    unsafe {
        let vert_module = render::create_shader_module(device, shaders::TEXT_VERT)?;
        let frag_module = render::create_shader_module(device, shaders::TEXT_COLOR_FRAG)?;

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

        let stride = std::mem::size_of::<TextVertex>() as u32;
        let binding_desc = vk::VertexInputBindingDescription::default()
            .binding(0)
            .stride(stride)
            .input_rate(vk::VertexInputRate::VERTEX);
        let attr_descs = [
            vk::VertexInputAttributeDescription::default()
                .location(0)
                .binding(0)
                .format(vk::Format::R32G32B32_SFLOAT)
                .offset(0),
            vk::VertexInputAttributeDescription::default()
                .location(1)
                .binding(0)
                .format(vk::Format::R32G32_SFLOAT)
                .offset(12),
            vk::VertexInputAttributeDescription::default()
                .location(2)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(20),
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

        // Premultiplied-alpha blend: src factor ONE (texels already premultiplied).
        let blend_attachment = vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(
                vk::ColorComponentFlags::R
                    | vk::ColorComponentFlags::G
                    | vk::ColorComponentFlags::B
                    | vk::ColorComponentFlags::A,
            )
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .alpha_blend_op(vk::BlendOp::ADD);
        let blend_state = vk::PipelineColorBlendStateCreateInfo::default()
            .attachments(std::slice::from_ref(&blend_attachment));

        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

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
        Ok(pipeline)
    }
}

impl FontRenderer {
    /// Build the full font renderer: FreeType, glyph atlas, Vulkan pipeline.
    ///
    /// # Safety
    ///
    /// Every Vulkan handle passed in must be valid, and the device must outlive what this returns, until it is cleaned up.
    pub unsafe fn new(
        device: &ash::Device,
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        command_pool: vk::CommandPool,
        graphics_queue: vk::Queue,
        render_pass: vk::RenderPass,
        dpi: u32,
    ) -> Result<Self, SiError> {
        unsafe {
            // ----------------------------------------------------------------
            // 1. Init FreeType + load the primary face and the fallback chain
            // ----------------------------------------------------------------
            let mut ft_library: ft::FT_Library = std::ptr::null_mut();
            if ft::FT_Init_FreeType(&mut ft_library) != 0 {
                return Err(SiError::Other("FreeType init failed".into()));
            }

            let mut faces: Vec<ft::FT_Face> = Vec::new();

            // Primary face — its failure is fatal (everything falls back to it).
            // The face borrows the embedded bytes for its whole lifetime, which
            // `'static` satisfies.
            let mut primary: ft::FT_Face = std::ptr::null_mut();
            if new_memory_face(ft_library, fonts::PRIMARY, &mut primary) != 0 {
                ft::FT_Done_FreeType(ft_library);
                return Err(SiError::Other(
                    "Failed to parse the embedded primary font".into(),
                ));
            }
            faces.push(primary);

            // Fallback faces — optional: a failure only narrows coverage.
            for (i, bytes) in fonts::FALLBACKS.iter().enumerate() {
                let mut face: ft::FT_Face = std::ptr::null_mut();
                if new_memory_face(ft_library, bytes, &mut face) == 0 {
                    faces.push(face);
                } else {
                    eprintln!("text.rs: embedded fallback font {i} could not be parsed");
                }
            }

            // 64pt rasterised at the supplied DPI (typically 96 × content_scale × font_scale)
            for &face in &faces {
                if ft::FT_Set_Char_Size(face, 0, 64 * 64, dpi, dpi) != 0 {
                    return Err(SiError::Other("FT_Set_Char_Size failed".into()));
                }
            }

            // Bold — optional too: without it, bold text just draws regular.
            let mut bold_face: ft::FT_Face = std::ptr::null_mut();
            if new_memory_face(ft_library, fonts::PRIMARY_BOLD, &mut bold_face) != 0
                || ft::FT_Set_Char_Size(bold_face, 0, 64 * 64, dpi, dpi) != 0
            {
                eprintln!("text.rs: embedded bold font could not be parsed");
                bold_face = std::ptr::null_mut();
            }

            // Scale the atlas with DPI so glyphs always fit.  At 96 DPI the atlas
            // is 1024² (baseline, unchanged).  Each doubling of DPI doubles both
            // glyph dimensions, so we need 4× the area — i.e. 2× the linear size.
            // Use round() not ceil() so small DPI bumps (e.g. 97 at 100% scale)
            // don't prematurely jump to 2048², quadrupling startup cost.
            let atlas_ratio = ((dpi as f32) / 96.0).round().max(1.0) as u32;
            let font_atlas_size: u32 = (1024 * atlas_ratio).min(8192);

            // Line metrics come from the primary face.
            let size_metrics = (*(*faces[0]).size).metrics;
            let ascender = size_metrics.ascender as f32 / 64.0;
            let descender = size_metrics.descender as f32 / 64.0;
            let line_height = ascender - descender;

            // ----------------------------------------------------------------
            // 2. Build the (initially ASCII-warmed) glyph atlas. Glyphs outside
            //    the warmup range are rasterized lazily by `ensure_glyph` and the
            //    dirty atlas re-uploaded by `flush_atlas`.
            // ----------------------------------------------------------------
            let atlas_sz = font_atlas_size as usize;
            let mut atlas_data = vec![0u8; atlas_sz * atlas_sz];
            let mut glyphs: HashMap<u32, GlyphInfo> = HashMap::new();

            let mut pen_x = 0i32;
            let mut pen_y = 0i32;
            let mut row_height = 0i32;

            for c in WARMUP_RANGE {
                if let Some(g) = rasterize_glyph(
                    &faces,
                    &mut atlas_data,
                    font_atlas_size,
                    &mut pen_x,
                    &mut pen_y,
                    &mut row_height,
                    c,
                ) {
                    glyphs.insert(c, g);
                }
            }

            // ----------------------------------------------------------------
            // 3. Upload atlas to Vulkan (R8_UNORM). The staging buffer is kept
            //    around so `flush_atlas` can re-upload newly rasterized glyphs.
            // ----------------------------------------------------------------
            let atlas_bytes = (atlas_sz * atlas_sz) as vk::DeviceSize;
            let (atlas_staging_buffer, atlas_staging_memory) = render::create_buffer(
                device,
                instance,
                physical_device,
                atlas_bytes,
                vk::BufferUsageFlags::TRANSFER_SRC,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )?;
            {
                let ptr = device.map_memory(
                    atlas_staging_memory,
                    0,
                    atlas_bytes,
                    vk::MemoryMapFlags::empty(),
                )? as *mut u8;
                std::ptr::copy_nonoverlapping(atlas_data.as_ptr(), ptr, atlas_bytes as usize);
                device.unmap_memory(atlas_staging_memory);
            }

            let (font_atlas_image, font_atlas_memory) = render::create_image_helper(
                device,
                instance,
                physical_device,
                crate::render::ImageSpec {
                    width: font_atlas_size,
                    height: font_atlas_size,
                    format: vk::Format::R8_UNORM,
                    tiling: vk::ImageTiling::OPTIMAL,
                    usage: vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
                    properties: vk::MemoryPropertyFlags::DEVICE_LOCAL,
                },
            )?;

            render::transition_image_layout(
                device,
                command_pool,
                graphics_queue,
                font_atlas_image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            );
            render::copy_buffer_to_image(
                device,
                command_pool,
                graphics_queue,
                atlas_staging_buffer,
                font_atlas_image,
                font_atlas_size,
                font_atlas_size,
            );
            render::transition_image_layout(
                device,
                command_pool,
                graphics_queue,
                font_atlas_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );

            // ----------------------------------------------------------------
            // 4. Image view + sampler
            // ----------------------------------------------------------------
            let view_info = vk::ImageViewCreateInfo::default()
                .image(font_atlas_image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(vk::Format::R8_UNORM)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .base_mip_level(0)
                        .level_count(1)
                        .base_array_layer(0)
                        .layer_count(1),
                );
            let font_atlas_view = device.create_image_view(&view_info, None)?;

            let sampler_info = vk::SamplerCreateInfo::default()
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR)
                .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .anisotropy_enable(false)
                .border_color(vk::BorderColor::INT_OPAQUE_BLACK)
                .unnormalized_coordinates(false)
                .compare_enable(false)
                .mipmap_mode(vk::SamplerMipmapMode::LINEAR);
            let font_atlas_sampler = device.create_sampler(&sampler_info, None)?;

            // ----------------------------------------------------------------
            // 5. Vertex buffer (host-visible, host-coherent)
            // ----------------------------------------------------------------
            let vertex_buffer =
                TextVertexBuffer::new(device, instance, physical_device, INITIAL_TEXT_VERTICES)?;

            // ----------------------------------------------------------------
            // 6. Descriptor set layout + pool + sets
            // ----------------------------------------------------------------
            let sampler_binding = vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_count(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT);
            let ds_layout_info = vk::DescriptorSetLayoutCreateInfo::default()
                .bindings(std::slice::from_ref(&sampler_binding));
            let descriptor_set_layout =
                device.create_descriptor_set_layout(&ds_layout_info, None)?;

            let pool_size = vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_FRAMES_IN_FLIGHT as u32);
            let pool_info = vk::DescriptorPoolCreateInfo::default()
                .pool_sizes(std::slice::from_ref(&pool_size))
                .max_sets(MAX_FRAMES_IN_FLIGHT as u32);
            let descriptor_pool = device.create_descriptor_pool(&pool_info, None)?;

            let layouts: Vec<vk::DescriptorSetLayout> =
                vec![descriptor_set_layout; MAX_FRAMES_IN_FLIGHT];
            let alloc_info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(descriptor_pool)
                .set_layouts(&layouts);
            let descriptor_sets = device.allocate_descriptor_sets(&alloc_info)?;

            let image_info = vk::DescriptorImageInfo::default()
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image_view(font_atlas_view)
                .sampler(font_atlas_sampler);
            for &ds in &descriptor_sets {
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(std::slice::from_ref(&image_info));
                device.update_descriptor_sets(&[write], &[]);
            }

            // ----------------------------------------------------------------
            // 7. Graphics pipeline
            // ----------------------------------------------------------------
            let vert_module = render::create_shader_module(device, shaders::TEXT_VERT)?;
            let frag_module = render::create_shader_module(device, shaders::TEXT_FRAG)?;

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

            let stride = std::mem::size_of::<TextVertex>() as u32;
            let binding_desc = vk::VertexInputBindingDescription::default()
                .binding(0)
                .stride(stride)
                .input_rate(vk::VertexInputRate::VERTEX);
            // Offsets: pos@0 (12B), texCoord@12 (8B), color@20 (16B)
            let attr_descs = [
                vk::VertexInputAttributeDescription::default()
                    .location(0)
                    .binding(0)
                    .format(vk::Format::R32G32B32_SFLOAT)
                    .offset(0),
                vk::VertexInputAttributeDescription::default()
                    .location(1)
                    .binding(0)
                    .format(vk::Format::R32G32_SFLOAT)
                    .offset(12),
                vk::VertexInputAttributeDescription::default()
                    .location(2)
                    .binding(0)
                    .format(vk::Format::R32G32B32A32_SFLOAT)
                    .offset(20),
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

            let push_range = vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX)
                .offset(0)
                .size(std::mem::size_of::<[f32; 2]>() as u32);

            let pl_info = vk::PipelineLayoutCreateInfo::default()
                .set_layouts(std::slice::from_ref(&descriptor_set_layout))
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

            // Optional color-glyph atlas (emoji). Failure disables emoji, not text.
            let raster_em_px = 64.0 * dpi as f32 / 72.0;
            let color = ColorAtlas::new(ColorAtlasSetup {
                device,
                instance,
                physical_device,
                command_pool,
                graphics_queue,
                render_pass,
                descriptor_set_layout,
                pipeline_layout,
                ft_library,
                atlas_size: font_atlas_size,
                raster_em_px,
            });

            Ok(FontRenderer {
                ft_library,
                faces,
                glyphs: RefCell::new(glyphs),
                missing: RefCell::new(std::collections::HashSet::new()),
                line_height,
                ascender,
                descender,
                dpi: dpi as f32,
                bold_face,
                bold: Cell::new(false),
                italic: Cell::new(false),
                styled_faces: RefCell::default(),
                styled_slots: RefCell::default(),
                styled: Cell::new(0),
                atlas_size: font_atlas_size,
                atlas_data: RefCell::new(atlas_data),
                pen_x: Cell::new(pen_x),
                pen_y: Cell::new(pen_y),
                row_height: Cell::new(row_height),
                dirty: Cell::new(false),
                font_atlas_image,
                font_atlas_memory,
                font_atlas_view,
                font_atlas_sampler,
                atlas_staging_buffer,
                atlas_staging_memory,
                vertex_buffer,
                descriptor_set_layout,
                descriptor_pool,
                descriptor_sets,
                pipeline_layout,
                pipeline,
                vertices: Vec::with_capacity(8192),
                color,
                color_vertices: Vec::new(),
            })
        }
    }

    /// Free all Vulkan and FreeType resources.
    /// The caller must ensure the device is idle before calling this
    /// (e.g. `device.device_wait_idle().unwrap()`).
    ///
    /// # Safety
    ///
    /// The GPU must be finished with everything this drew (wait for the device to go idle first), and it must not be used afterwards.
    pub unsafe fn destroy(&self, device: &ash::Device) {
        unsafe {
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_descriptor_pool(self.descriptor_pool, None);
            device.destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            self.vertex_buffer.destroy(device);
            device.destroy_sampler(self.font_atlas_sampler, None);
            device.destroy_image_view(self.font_atlas_view, None);
            device.destroy_image(self.font_atlas_image, None);
            device.free_memory(self.font_atlas_memory, None);
            device.destroy_buffer(self.atlas_staging_buffer, None);
            device.free_memory(self.atlas_staging_memory, None);
            if let Some(ca) = &self.color {
                ca.destroy(device);
            }
            for &face in &self.faces {
                ft::FT_Done_Face(face);
            }
            if !self.bold_face.is_null() {
                ft::FT_Done_Face(self.bold_face);
            }
            for styled in self.styled_faces.borrow_mut().drain(..) {
                ft::FT_Done_Face(styled.face);
            }
            ft::FT_Done_FreeType(self.ft_library);
        }
    }

    // ---- Dynamic glyph atlas ----------------------------------------------

    /// Return `cp`'s glyph, rasterizing and packing it into the atlas on first
    /// use. Returns `None` when no loaded face contains the codepoint or the
    /// atlas is full; the caller then advances like a space. Cheap and `&self`
    /// so the measurement/layout API can call it freely.
    fn ensure_glyph(&self, cp: u32) -> Option<GlyphInfo> {
        if cp < 32 {
            return None;
        }
        let slot = self.styled.get();
        if slot > 0
            && let Some(g) = self.ensure_styled_glyph(slot, cp)
        {
            return Some(g);
        }
        if (self.bold.get() || self.italic.get())
            && let Some(g) = self.ensure_variant_glyph(cp, self.bold.get(), self.italic.get())
        {
            return Some(g);
        }
        if let Some(g) = self.glyphs.borrow().get(&cp).copied() {
            return Some(g);
        }
        if let Some(ca) = &self.color
            && let Some(g) = ca.glyphs.borrow().get(&cp).copied()
        {
            return Some(g);
        }
        if self.missing.borrow().contains(&cp) {
            return None;
        }

        // Monochrome faces first (text, including symbols both fonts share),
        // then the color atlas (pictographic emoji absent from the text fonts).
        let mut px = self.pen_x.get();
        let mut py = self.pen_y.get();
        let mut rh = self.row_height.get();
        let result = {
            let mut data = self.atlas_data.borrow_mut();
            unsafe {
                rasterize_glyph(
                    &self.faces,
                    &mut data,
                    self.atlas_size,
                    &mut px,
                    &mut py,
                    &mut rh,
                    cp,
                )
            }
        };
        self.pen_x.set(px);
        self.pen_y.set(py);
        self.row_height.set(rh);

        if let Some(g) = result {
            self.dirty.set(true);
            self.glyphs.borrow_mut().insert(cp, g);
            return Some(g);
        }
        if let Some(ca) = &self.color
            && let Some(g) = ca.ensure(cp)
        {
            return Some(g);
        }
        self.missing.borrow_mut().insert(cp);
        None
    }

    /// The bold or italic glyph, kept in the same atlas under its own key. `None`
    /// for what the bold face lacks (an icon, an emoji), which then draws regular.
    /// Italic is the face's own glyph slanted.
    fn ensure_variant_glyph(&self, cp: u32, bold: bool, italic: bool) -> Option<GlyphInfo> {
        if bold && self.bold_face.is_null() {
            return None;
        }
        let mut key = cp;
        if bold {
            key |= BOLD_GLYPH;
        }
        if italic {
            key |= ITALIC_GLYPH;
        }
        if let Some(g) = self.glyphs.borrow().get(&key).copied() {
            return Some(g);
        }
        if self.missing.borrow().contains(&key) {
            return None;
        }
        let (mut px, mut py, mut rh) = (self.pen_x.get(), self.pen_y.get(), self.row_height.get());
        let result = {
            let mut data = self.atlas_data.borrow_mut();
            let bold_faces = [self.bold_face];
            let faces: &[ft::FT_Face] = if bold { &bold_faces } else { &self.faces };
            unsafe {
                rasterize_glyph_as(
                    faces,
                    &mut data,
                    self.atlas_size,
                    &mut px,
                    &mut py,
                    &mut rh,
                    cp,
                    italic,
                )
            }
        };
        self.pen_x.set(px);
        self.pen_y.set(py);
        self.row_height.set(rh);
        match result {
            Some(g) => {
                self.dirty.set(true);
                self.glyphs.borrow_mut().insert(key, g);
                Some(g)
            }
            None => {
                self.missing.borrow_mut().insert(key);
                None
            }
        }
    }

    /// Draw and measure bold until told otherwise. Every caller that turns it on
    /// turns it off again before its next row.
    pub fn set_bold(&self, bold: bool) {
        self.bold.set(bold);
    }

    /// Draw slanted until told otherwise, as [`FontRenderer::set_bold`].
    pub fn set_italic(&self, italic: bool) {
        self.italic.set(italic);
    }

    /// The slot of `family`'s face closest to `bold` and `italic`, loading it the
    /// first time, for [`FontRenderer::set_styled`]. The family is found with
    /// `sicompass_sdk::fonts::face`, as the provider that laid the text out found
    /// it. An empty family, or one not installed with no stand-in, is the app's own
    /// font (its bold face for `bold`), loaded as a styled face too so that every
    /// styled advance is the font's exact width, as the provider measured it.
    /// `0` when no face could be loaded, which draws the app's font as it is.
    pub fn styled_face(&self, family: &str, bold: bool, italic: bool) -> u8 {
        let key = (family.trim().to_lowercase(), bold, italic);
        if let Some(&slot) = self.styled_slots.borrow().get(&key) {
            return slot;
        }
        let (bytes, index): (std::sync::Arc<[u8]>, u32) =
            match sicompass_sdk::fonts::face(family, bold, italic) {
                Some(face) => (std::sync::Arc::clone(face.bytes()), face.index()),
                None => {
                    // The app's font stands in. Its bold for bold, and the key it
                    // is loaded under is shared, so one copy serves every family
                    // that falls back.
                    let app_key = (String::new(), bold, false);
                    if key != app_key {
                        let slot = self.styled_face("", bold, false);
                        self.styled_slots.borrow_mut().insert(key, slot);
                        return slot;
                    }
                    let bytes = if bold {
                        fonts::PRIMARY_BOLD
                    } else {
                        fonts::PRIMARY
                    };
                    (std::sync::Arc::from(bytes), 0)
                }
            };
        let slot = self.load_styled_face(bytes, index).unwrap_or(0);
        self.styled_slots.borrow_mut().insert(key, slot);
        slot
    }

    fn load_styled_face(&self, bytes: std::sync::Arc<[u8]>, index: u32) -> Option<u8> {
        if self.styled_faces.borrow().len() >= MAX_STYLED_FACES {
            return None;
        }
        unsafe {
            let mut face: ft::FT_Face = std::ptr::null_mut();
            if ft::FT_New_Memory_Face(
                self.ft_library,
                bytes.as_ptr(),
                bytes.len() as ft::FT_Long,
                index as ft::FT_Long,
                &mut face,
            ) != 0
            {
                return None;
            }
            let dpi = self.dpi.round() as u32;
            if ft::FT_Set_Char_Size(face, 0, (STYLED_RASTER_PT * 64) as ft::FT_F26Dot6, dpi, dpi)
                != 0
            {
                ft::FT_Done_Face(face);
                return None;
            }
            let em = f32::from((*face).units_per_EM.max(1));
            let underline = (
                -f32::from((*face).underline_position) / em,
                (f32::from((*face).underline_thickness) / em).max(1.0 / 30.0),
            );
            let mut faces = self.styled_faces.borrow_mut();
            faces.push(StyledFace {
                face,
                _bytes: bytes,
                underline,
            });
            Some(faces.len() as u8)
        }
    }

    /// Draw and measure in styled face `slot` (from [`FontRenderer::styled_face`])
    /// until told otherwise, `0` for the app's font. A character the face lacks is
    /// drawn from the app's font. Every caller that sets one sets `0` again.
    pub fn set_styled(&self, slot: u8) {
        self.styled.set(slot);
    }

    /// How many pixels an em is at `scale`: the scale a styled text of `em` pixels
    /// needs is `em / em_px(1.0)`.
    pub fn em_px(&self, scale: f32) -> f32 {
        64.0 * self.dpi / 72.0 * scale
    }

    /// Where styled face `slot` draws an underline below the baseline and how
    /// thick, as shares of the em. The app font's for slot `0`.
    pub fn styled_underline(&self, slot: u8) -> (f32, f32) {
        let faces = self.styled_faces.borrow();
        slot.checked_sub(1)
            .and_then(|i| faces.get(usize::from(i)))
            .map_or((0.1, 0.05), |f| f.underline)
    }

    /// Glyph `cp` of styled face `slot`, kept in the same atlas under its own key.
    /// Its advance is the font's own, unhinted, so a line is as wide as the
    /// provider measured it. `None` for what the face lacks.
    fn ensure_styled_glyph(&self, slot: u8, cp: u32) -> Option<GlyphInfo> {
        let key = cp | (u32::from(slot) << STYLED_SHIFT);
        if let Some(g) = self.glyphs.borrow().get(&key).copied() {
            return Some(g);
        }
        if self.missing.borrow().contains(&key) {
            return None;
        }
        let face = self
            .styled_faces
            .borrow()
            .get(usize::from(slot) - 1)
            .map(|f| f.face)?;
        let (mut px, mut py, mut rh) = (self.pen_x.get(), self.pen_y.get(), self.row_height.get());
        let result = {
            let mut data = self.atlas_data.borrow_mut();
            unsafe {
                rasterize_glyph(
                    &[face],
                    &mut data,
                    self.atlas_size,
                    &mut px,
                    &mut py,
                    &mut rh,
                    cp,
                )
                .map(|g| styled_metrics(g, (*(*face).glyph).linearHoriAdvance))
            }
        };
        self.pen_x.set(px);
        self.pen_y.set(py);
        self.row_height.set(rh);
        match result {
            Some(g) => {
                self.dirty.set(true);
                self.glyphs.borrow_mut().insert(key, g);
                Some(g)
            }
            None => {
                self.missing.borrow_mut().insert(key);
                None
            }
        }
    }

    /// Horizontal advance of `ch` in atlas pixels, ensuring the glyph exists.
    /// Unknown codepoints fall back to the space advance so layout progresses.
    /// A tab is [`TAB_WIDTH_SPACES`] spaces wide.
    fn advance(&self, ch: char) -> f32 {
        if ch == '\t' {
            return self.space_advance() * TAB_WIDTH_SPACES;
        }
        if let Some(g) = self.ensure_glyph(ch as u32)
            && g.advance > 0.0
        {
            return g.advance;
        }
        self.space_advance()
    }

    fn space_advance(&self) -> f32 {
        self.ensure_glyph(' ' as u32)
            .map(|g| g.advance)
            .unwrap_or(0.0)
    }

    /// Re-upload the CPU atlas to the GPU image if glyphs were added since the
    /// last flush. Must run outside a render pass (it transitions image layout)
    /// and after all `prepare_*`/measurement calls for the frame.
    ///
    /// # Safety
    ///
    /// `device`, `command_pool` and `queue` must be valid, no other thread may be using the queue, and no render pass may be recording.
    pub unsafe fn flush_atlas(
        &self,
        device: &ash::Device,
        command_pool: vk::CommandPool,
        queue: vk::Queue,
    ) {
        unsafe {
            if self.dirty.get() {
                let atlas_bytes =
                    (self.atlas_size as usize * self.atlas_size as usize) as vk::DeviceSize;
                {
                    let data = self.atlas_data.borrow();
                    let ptr = device
                        .map_memory(
                            self.atlas_staging_memory,
                            0,
                            atlas_bytes,
                            vk::MemoryMapFlags::empty(),
                        )
                        .unwrap() as *mut u8;
                    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, atlas_bytes as usize);
                    device.unmap_memory(self.atlas_staging_memory);
                }
                render::transition_image_layout(
                    device,
                    command_pool,
                    queue,
                    self.font_atlas_image,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                );
                render::copy_buffer_to_image(
                    device,
                    command_pool,
                    queue,
                    self.atlas_staging_buffer,
                    self.font_atlas_image,
                    self.atlas_size,
                    self.atlas_size,
                );
                render::transition_image_layout(
                    device,
                    command_pool,
                    queue,
                    self.font_atlas_image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
                self.dirty.set(false);
            }

            if let Some(ca) = &self.color {
                ca.flush(device, command_pool, queue);
            }
        }
    }

    // ---- Frame helpers -----------------------------------------------------

    /// Reset the CPU-side vertex accumulators.
    pub fn begin_text_rendering(&mut self) {
        self.vertices.clear();
        self.color_vertices.clear();
    }

    /// Append text quads to the CPU vertex buffer.
    pub fn prepare_text_for_rendering(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        scale: f32,
        color: u32,
    ) {
        self.prepare_text_xf(text, x, y, scale, color, 1.0, glam::Affine2::IDENTITY);
    }

    /// Append text quads at `opacity` (0 to 1), each glyph's corners moved by `xf`,
    /// which maps screen pixels to screen pixels. The colour's own alpha byte is not
    /// read, as it never was for text.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_text_xf(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        scale: f32,
        color: u32,
        opacity: f32,
        xf: glam::Affine2,
    ) {
        let [r, g, b, _] = crate::color::to_linear(color);
        let col = [r, g, b, opacity.clamp(0.0, 1.0)];
        let identity = xf == glam::Affine2::IDENTITY;

        let mut cx = x;
        let space_adv = self.space_advance();
        for ch in text.chars() {
            // A tab draws nothing and moves as far as `advance` measures it.
            if ch == '\t' {
                cx += space_adv * TAB_WIDTH_SPACES * scale;
                continue;
            }
            // Rasterize on demand; an unsupported codepoint advances like a space.
            let gi = match self.ensure_glyph(ch as u32) {
                Some(g) => g,
                None => {
                    cx += space_adv * scale;
                    continue;
                }
            };

            // Glyphs with no bitmap (e.g. space) still advance but emit no quad.
            if gi.size[0] > 0.0 && gi.size[1] > 0.0 {
                let xpos = cx + gi.bearing[0] * scale;
                let ypos = y - gi.bearing[1] * scale;
                let w = gi.size[0] * scale;
                let h = gi.size[1] * scale;
                let [u0, v0] = gi.uv_min;
                let [u1, v1] = gi.uv_max;
                // Bottom left, top left, top right, bottom right.
                let mut corners = [
                    [xpos, ypos + h],
                    [xpos, ypos],
                    [xpos + w, ypos],
                    [xpos + w, ypos + h],
                ];
                if !identity {
                    corners = corners.map(|p| xf.transform_point2(glam::Vec2::from(p)).to_array());
                }
                let uvs = [[u0, v1], [u0, v0], [u1, v0], [u1, v1]];

                // Color glyphs (emoji) go to the separate RGBA pipeline.
                let buf = if gi.is_color {
                    &mut self.color_vertices
                } else {
                    &mut self.vertices
                };
                if buf.len() + 6 <= MAX_TEXT_VERTICES {
                    // Two clockwise triangles (bottom-left origin, Y grows down)
                    for i in [0, 1, 2, 0, 2, 3] {
                        buf.push(TextVertex {
                            pos: [corners[i][0], corners[i][1], 0.0],
                            tex_coord: uvs[i],
                            color: col,
                        });
                    }
                }
            }

            cx += gi.advance * scale;
        }
    }

    /// How many plain and colour-glyph vertices this frame has, for
    /// [`crate::render::begin_layer`].
    pub fn vertex_counts(&self) -> (usize, usize) {
        (self.vertices.len(), self.color_vertices.len())
    }

    /// Grow the vertex buffers so this frame's text fits, before the frame's
    /// command buffer is recorded. When one has to grow this waits for the
    /// device to go idle first, since the other frame in flight may still be
    /// drawing from it. Each growth doubles a buffer, so that happens a handful
    /// of times at most. A buffer that fails to grow keeps drawing what fits.
    ///
    /// # Safety
    ///
    /// No command buffer that uses these buffers may be recording.
    pub unsafe fn reserve_vertex_buffers(
        &mut self,
        device: &ash::Device,
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
    ) {
        let plain = grown_vertex_capacity(self.vertex_buffer.capacity, self.vertices.len());
        let color = self.color.as_ref().and_then(|ca| {
            grown_vertex_capacity(ca.vertex_buffer.capacity, self.color_vertices.len())
        });
        if plain.is_none() && color.is_none() {
            return;
        }
        unsafe {
            if let Err(e) = device.device_wait_idle() {
                tracing::warn!("text vertex buffer not grown, device_wait_idle failed: {e}");
                return;
            }
            if let Some(capacity) = plain
                && let Err(e) = self
                    .vertex_buffer
                    .grow(device, instance, physical_device, capacity)
            {
                tracing::warn!("text vertex buffer not grown to {capacity} vertices: {e}");
            }
            if let Some(capacity) = color
                && let Some(ca) = self.color.as_mut()
                && let Err(e) = ca
                    .vertex_buffer
                    .grow(device, instance, physical_device, capacity)
            {
                tracing::warn!("colour glyph vertex buffer not grown to {capacity} vertices: {e}");
            }
        }
    }

    /// Copy this frame's vertices to the GPU. Returns how many plain and how many
    /// colour-glyph vertices fit, which is what can be drawn.
    ///
    /// # Safety
    ///
    /// No command buffer that the GPU is still executing may be drawing from these buffers.
    pub unsafe fn upload(&self, device: &ash::Device) -> (usize, usize) {
        unsafe {
            let plain = self.vertex_buffer.upload(device, &self.vertices) as usize;
            let color = self.color.as_ref().map_or(0, |ca| {
                ca.vertex_buffer.upload(device, &self.color_vertices) as usize
            });
            (plain, color)
        }
    }

    /// Draw the uploaded plain glyphs in `plain`, then the colour glyphs in `color`.
    ///
    /// # Safety
    ///
    /// `command_buffer` must be recording, inside the render pass this was made for, and
    /// [`Self::upload`] must have been called for this frame.
    pub unsafe fn draw_range(
        &self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        frame: usize,
        extent: vk::Extent2D,
        plain: std::ops::Range<usize>,
        color: std::ops::Range<usize>,
    ) {
        unsafe {
            let screen = [extent.width as f32, extent.height as f32];

            // Monochrome text pass.
            if !plain.is_empty() {
                device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
                device.cmd_push_constants(
                    cb,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::VERTEX,
                    0,
                    std::slice::from_raw_parts(screen.as_ptr() as *const u8, 8),
                );
                device.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.pipeline_layout,
                    0,
                    &[self.descriptor_sets[frame % self.descriptor_sets.len()]],
                    &[],
                );
                device.cmd_bind_vertex_buffers(cb, 0, &[self.vertex_buffer.buffer], &[0]);
                device.cmd_draw(cb, plain.len() as u32, 1, plain.start as u32, 0);
            }

            // Color-glyph (emoji) pass — shares the pipeline layout, uses the RGBA
            // pipeline + descriptor set bound to the color atlas.
            if let Some(ca) = &self.color
                && !color.is_empty()
            {
                device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, ca.pipeline);
                device.cmd_push_constants(
                    cb,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::VERTEX,
                    0,
                    std::slice::from_raw_parts(screen.as_ptr() as *const u8, 8),
                );
                device.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.pipeline_layout,
                    0,
                    &[ca.descriptor_sets[frame % ca.descriptor_sets.len()]],
                    &[],
                );
                device.cmd_bind_vertex_buffers(cb, 0, &[ca.vertex_buffer.buffer], &[0]);
                device.cmd_draw(cb, color.len() as u32, 1, color.start as u32, 0);
            }
        }
    }

    // ---- Font metric helpers (mirrors C text.c) ----------------------------

    /// Convert a desired point size to a scale factor for glyph coordinates.
    pub fn get_text_scale(&self, desired_pt: f32) -> f32 {
        let desired_px = desired_pt * self.dpi / 72.0;
        desired_px / self.line_height
    }

    /// Line height in pixels at the given scale plus top/bottom padding.
    pub fn get_line_height(&self, scale: f32, padding: f32) -> f32 {
        self.line_height * scale + padding * 2.0
    }

    /// Width of the 'M' character in pixels at the given scale (em width).
    pub fn get_width_em(&self, scale: f32) -> f32 {
        self.ensure_glyph('M' as u32)
            .map(|g| g.advance)
            .unwrap_or(0.0)
            * scale
    }

    /// Pixel width of `text` at `scale` (sum of glyph advances).
    pub fn measure_text_width(&self, text: &str, scale: f32) -> f32 {
        text.chars().map(|ch| self.advance(ch) * scale).sum()
    }

    /// The widest advance of a letter, digit or sign on the keyboard: a line of them is
    /// at most as long as that many of it.
    pub(crate) fn widest_ascii_advance(&self) -> f32 {
        (' '..='~').map(|ch| self.advance(ch)).fold(0.0, f32::max)
    }

    /// Pixel offset, within a [`CaretWindow`] over `source`, of source byte
    /// offset `b`. Offsets before the window start clamp to its left edge.
    pub fn window_offset_x(&self, window: &CaretWindow, source: &str, b: usize, scale: f32) -> f32 {
        let b = b.clamp(window.start, source.len());
        window.text_dx + self.measure_text_width(&source[window.start..b], scale)
    }

    /// Longest prefix of `text` that fits in `max_width` pixels, with an
    /// ellipsis appended when the text had to be cut.
    ///
    /// For single-line chrome (the header, the parent line) that cannot wrap
    /// without shifting every row below it. Borrows `text` unchanged in the
    /// common case where it already fits.
    pub fn truncate_to_width<'a>(&self, text: &'a str, scale: f32, max_width: f32) -> Cow<'a, str> {
        if self.measure_text_width(text, scale) <= max_width {
            return Cow::Borrowed(text);
        }
        const ELLIPSIS: char = '\u{2026}';
        let budget = max_width - self.advance(ELLIPSIS) * scale;
        if budget <= 0.0 {
            return Cow::Owned(String::new());
        }
        let mut w = 0.0;
        let mut end = 0;
        for (bi, ch) in text.char_indices() {
            let cw = self.advance(ch) * scale;
            if w + cw > budget {
                break;
            }
            w += cw;
            end = bi + ch.len_utf8();
        }
        let mut out = String::with_capacity(end + ELLIPSIS.len_utf8());
        out.push_str(&text[..end]);
        out.push(ELLIPSIS);
        Cow::Owned(out)
    }

    /// The slice of `text` to show in a single-line field `max_width` wide that
    /// keeps the caret at byte offset `cursor` visible.
    ///
    /// Overlong values elide from the **front** with a leading ellipsis: the
    /// caret is normally near the end of what is being typed, so keeping the
    /// tail in view matters more than keeping the head. Text, caret and any
    /// selection rects all derive from this one call, so they cannot disagree
    /// about where the window starts.
    pub fn caret_window(
        &self,
        text: &str,
        cursor: usize,
        scale: f32,
        max_width: f32,
    ) -> CaretWindow {
        // Snap to a char boundary so every slice below is valid.
        let cursor = (0..=cursor.min(text.len()))
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        let head_w = self.measure_text_width(&text[..cursor], scale);
        if self.measure_text_width(text, scale) <= max_width {
            return CaretWindow {
                text: text.to_string(),
                start: 0,
                text_dx: 0.0,
                caret_dx: head_w,
            };
        }
        const ELLIPSIS: &str = "\u{2026}";
        let ell_w = self.advance('\u{2026}') * scale;
        if head_w <= max_width - ell_w {
            // The caret still fits from the start — only the tail is cut.
            return CaretWindow {
                text: self.truncate_to_width(text, scale, max_width).into_owned(),
                start: 0,
                text_dx: 0.0,
                caret_dx: head_w,
            };
        }
        // Elide from the front, walking back from the caret while it fits.
        let budget = (max_width - ell_w).max(0.0);
        let mut start = cursor;
        let mut w = 0.0;
        for (bi, ch) in text[..cursor].char_indices().rev() {
            let cw = self.advance(ch) * scale;
            if w + cw > budget {
                break;
            }
            w += cw;
            start = bi;
        }
        let mut out = String::from(ELLIPSIS);
        out.push_str(&self.truncate_to_width(&text[start..], scale, budget));
        CaretWindow {
            text: out,
            start,
            text_dx: ell_w,
            caret_dx: ell_w + w,
        }
    }

    /// Number of lines required to render `text` with word-wrapping at `max_width` pixels.
    pub fn count_wrapped_lines(&self, text: &str, scale: f32, max_width: f32) -> usize {
        self.compute_wrap_lines(text, scale, max_width).len().max(1)
    }

    /// Render `text` with word-wrapping. All lines start at `x`; the first line
    /// baseline is `y`, subsequent lines advance by `line_height`. Returns line count.
    pub fn prepare_text_wrapped(
        &mut self,
        text: &str,
        (x, y): (f32, f32),
        scale: f32,
        max_width: f32,
        line_height: f32,
        color: u32,
    ) -> usize {
        let lines = self.compute_wrap_lines(text, scale, max_width);
        let count = lines.len().max(1);
        for (n, line) in lines.iter().enumerate() {
            let line_y = y + n as f32 * line_height;
            self.prepare_text_for_rendering(line, x, line_y, scale, color);
        }
        count
    }

    /// Word-wrap `text`, returning each line with its starting byte offset in the original text.
    pub fn wrap_lines_with_offsets(
        &self,
        text: &str,
        scale: f32,
        max_width: f32,
    ) -> Vec<(String, usize)> {
        self.compute_wrap_lines_hanging(text, scale, max_width, max_width)
    }

    /// Word-wrap `text` with the first line wrapped at `first_width` and every
    /// subsequent line at `rest_width` (a reverse hanging indent: a wide
    /// content column whose first line is shortened by a preceding
    /// breadcrumb/prefix). Returns each line with its starting byte offset.
    pub fn wrap_lines_with_offsets_hanging(
        &self,
        text: &str,
        scale: f32,
        first_width: f32,
        rest_width: f32,
    ) -> Vec<(String, usize)> {
        self.compute_wrap_lines_hanging(text, scale, first_width, rest_width)
    }

    /// Split `text` into the visual line segments a renderer draws, each as
    /// `(byte_start, byte_end, char_start)` into the original `text`.
    ///
    /// With `wrap` = `Some((first_width, rest_width))` the text is word-wrapped
    /// like [`Self::wrap_lines_with_offsets_hanging`]; with `None` it breaks
    /// only on explicit `\n`. `char_start` is the character index of the
    /// segment's first char, so callers can map character-indexed match
    /// positions onto each segment.
    pub fn line_segments(
        &self,
        text: &str,
        scale: f32,
        wrap: Option<(f32, f32)>,
    ) -> Vec<(usize, usize, u32)> {
        if let Some((first_width, rest_width)) = wrap {
            return self
                .compute_wrap_lines_hanging(text, scale, first_width, rest_width)
                .into_iter()
                .map(|(line, byte_start)| {
                    let byte_end = byte_start + line.len();
                    let char_start = text[..byte_start].chars().count() as u32;
                    (byte_start, byte_end, char_start)
                })
                .collect();
        }

        let mut segs: Vec<(usize, usize, u32)> = Vec::new();
        let mut seg_byte_start = 0usize;
        let mut seg_char_start = 0u32;
        for (char_index, (bi, c)) in (0u32..).zip(text.char_indices()) {
            if c == '\n' {
                segs.push((seg_byte_start, bi, seg_char_start));
                seg_byte_start = bi + 1;
                seg_char_start = char_index + 1;
            }
        }
        segs.push((seg_byte_start, text.len(), seg_char_start));
        segs
    }

    /// Word-wrap `text` into lines with their starting byte offsets. The first
    /// line is wrapped at `first_width`, every subsequent line at `rest_width`
    /// (pass the same value for both for uniform wrapping). Explicit `\n` also
    /// break lines.
    fn compute_wrap_lines_hanging(
        &self,
        text: &str,
        scale: f32,
        first_width: f32,
        rest_width: f32,
    ) -> Vec<(String, usize)> {
        if text.is_empty() {
            return vec![(String::new(), 0)];
        }

        // Advance of the char starting at byte `i`, decoded as one codepoint
        // (`i` is always on a char boundary). Unknown codepoints advance like
        // a space so wrapping still progresses.
        let adv = |i: usize| -> f32 {
            let ch = text[i..].chars().next().unwrap_or(' ');
            self.advance(ch) * scale
        };

        let bytes = text.as_bytes();
        let n = bytes.len();
        let mut lines: Vec<(String, usize)> = Vec::new();
        let mut line_start = 0usize;
        let mut line_width = 0.0f32;
        let mut last_space: Option<usize> = None;
        let mut last_fit = 0usize;
        let mut i = 0usize;

        let char_len = |b: u8| -> usize {
            if b < 0x80 {
                1
            } else if b < 0xE0 {
                2
            } else if b < 0xF0 {
                3
            } else {
                4
            }
        };

        while i < n {
            let b = bytes[i];
            let clen = char_len(b);
            // The first line is narrowed by the breadcrumb/prefix; the rest
            // use the full content width.
            let max_width = if lines.is_empty() {
                first_width
            } else {
                rest_width
            };

            if b == b'\n' {
                lines.push((text[line_start..i].to_owned(), line_start));
                line_start = i + 1;
                line_width = 0.0;
                last_space = None;
                last_fit = line_start;
                i = line_start;
                continue;
            }

            let next_width = line_width + adv(i);

            if next_width > max_width && i > line_start {
                let break_end = if let Some(sp) = last_space {
                    sp
                } else {
                    last_fit.max(line_start + char_len(bytes[line_start]))
                };
                lines.push((text[line_start..break_end].to_owned(), line_start));
                line_start = break_end;
                if line_start < n && bytes[line_start] == b' ' {
                    line_start += 1;
                }
                line_width = 0.0;
                last_space = None;
                last_fit = line_start;
                i = line_start;
                continue;
            }

            if b == b' ' {
                last_space = Some(i);
            }
            last_fit = i + clen;
            line_width = next_width;
            i += clen;
        }

        lines.push((text[line_start..].to_owned(), line_start));
        lines
    }

    /// Split `text` into wrapped line strings given `max_width` pixels per line.
    ///
    /// Uniform wrapping is the `first_width == rest_width` case of
    /// [`Self::compute_wrap_lines_hanging`]. Sharing one implementation keeps
    /// the line count reserved by `count_wrapped_lines` identical to the
    /// segments the highlight renderer actually draws.
    fn compute_wrap_lines(&self, text: &str, scale: f32, max_width: f32) -> Vec<String> {
        self.compute_wrap_lines_hanging(text, scale, max_width, max_width)
            .into_iter()
            .map(|(line, _)| line)
            .collect()
    }

    // ---- Cleanup -----------------------------------------------------------

    /// # Safety
    ///
    /// The GPU must be finished with everything this drew (wait for the device to go idle first), and it must not be used afterwards.
    pub unsafe fn cleanup(&self, device: &ash::Device) {
        unsafe {
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_descriptor_pool(self.descriptor_pool, None);
            device.destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            self.vertex_buffer.destroy(device);
            device.destroy_sampler(self.font_atlas_sampler, None);
            device.destroy_image_view(self.font_atlas_view, None);
            device.destroy_image(self.font_atlas_image, None);
            device.free_memory(self.font_atlas_memory, None);
            device.destroy_buffer(self.atlas_staging_buffer, None);
            device.free_memory(self.atlas_staging_memory, None);
            if let Some(ca) = &self.color {
                ca.destroy(device);
            }
            for &face in &self.faces {
                ft::FT_Done_Face(face);
            }
            ft::FT_Done_FreeType(self.ft_library);
        }
    }
}

/// Build a minimal FontRenderer with zeroed Vulkan/FT handles for math-only
/// tests. With no faces loaded, `ensure_glyph` never rasterizes — it only
/// reads back the pre-seeded `glyphs` map, so these tests stay Vulkan-free.
#[cfg(test)]
pub(crate) fn fr_from_glyphs(
    dpi: f32,
    line_height: f32,
    glyphs: HashMap<u32, GlyphInfo>,
) -> FontRenderer {
    FontRenderer {
        ft_library: std::ptr::null_mut(),
        faces: Vec::new(),
        bold_face: std::ptr::null_mut(),
        bold: Cell::new(false),
        italic: Cell::new(false),
        styled_faces: RefCell::default(),
        styled_slots: RefCell::default(),
        styled: Cell::new(0),
        glyphs: RefCell::new(glyphs),
        missing: RefCell::new(std::collections::HashSet::new()),
        line_height,
        ascender: line_height * 0.8,
        descender: -(line_height * 0.2),
        dpi,
        atlas_size: 0,
        atlas_data: RefCell::new(Vec::new()),
        pen_x: Cell::new(0),
        pen_y: Cell::new(0),
        row_height: Cell::new(0),
        dirty: Cell::new(false),
        font_atlas_image: vk::Image::null(),
        font_atlas_memory: vk::DeviceMemory::null(),
        font_atlas_view: vk::ImageView::null(),
        font_atlas_sampler: vk::Sampler::null(),
        atlas_staging_buffer: vk::Buffer::null(),
        atlas_staging_memory: vk::DeviceMemory::null(),
        vertex_buffer: TextVertexBuffer::null(),
        descriptor_set_layout: vk::DescriptorSetLayout::null(),
        descriptor_pool: vk::DescriptorPool::null(),
        descriptor_sets: Vec::new(),
        pipeline_layout: vk::PipelineLayout::null(),
        pipeline: vk::Pipeline::null(),
        vertices: Vec::new(),
        color: None,
        color_vertices: Vec::new(),
    }
}

/// Vulkan-free `FontRenderer` for layout maths: every Latin-1 codepoint
/// advances by `advance`, so pixel widths are exactly `chars * advance * scale`.
#[cfg(test)]
pub(crate) fn make_fr_uniform(advance: f32) -> FontRenderer {
    let mut glyphs = HashMap::new();
    for cp in 32u32..256 {
        glyphs.insert(
            cp,
            GlyphInfo {
                advance,
                ..GlyphInfo::default()
            },
        );
    }
    fr_from_glyphs(96.0, 20.0, glyphs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_vertex_buffer_grows_by_doubling_up_to_the_cap() {
        // A frame that fits never reallocates.
        assert_eq!(grown_vertex_capacity(INITIAL_TEXT_VERTICES, 0), None);
        assert_eq!(
            grown_vertex_capacity(INITIAL_TEXT_VERTICES, INITIAL_TEXT_VERTICES),
            None
        );
        // One vertex too many doubles it.
        assert_eq!(
            grown_vertex_capacity(INITIAL_TEXT_VERTICES, INITIAL_TEXT_VERTICES + 1),
            Some(INITIAL_TEXT_VERTICES * 2)
        );
        // A big jump goes straight to the power of two that holds it.
        assert_eq!(
            grown_vertex_capacity(INITIAL_TEXT_VERTICES, 300_000),
            Some(524_288)
        );
        // An 8K screen of unscaled 8×16 px glyphs fits under the cap.
        let full_8k = (7680 / 8) * (4320 / 16) * 6;
        let grown = grown_vertex_capacity(INITIAL_TEXT_VERTICES, full_8k).unwrap();
        assert!(grown >= full_8k && grown <= MAX_TEXT_VERTICES);
        // Never past the cap, and nothing to do once there.
        assert_eq!(
            grown_vertex_capacity(INITIAL_TEXT_VERTICES, MAX_TEXT_VERTICES + 6),
            Some(MAX_TEXT_VERTICES)
        );
        assert_eq!(
            grown_vertex_capacity(MAX_TEXT_VERTICES, MAX_TEXT_VERTICES + 6),
            None
        );
    }

    fn make_fr(dpi: f32, line_height: f32, m_advance: f32) -> FontRenderer {
        let mut glyphs = HashMap::new();
        glyphs.insert(
            'M' as u32,
            GlyphInfo {
                advance: m_advance,
                ..GlyphInfo::default()
            },
        );
        fr_from_glyphs(dpi, line_height, glyphs)
    }

    // ---- get_text_scale ---

    #[test]
    fn text_scale_12pt_96dpi() {
        let fr = make_fr(96.0, 20.0, 10.0);
        // 12pt at 96dpi = 16px; scale = 16/20 = 0.8
        let s = fr.get_text_scale(12.0);
        assert!((s - 0.8).abs() < 1e-3, "expected 0.8, got {s}");
    }

    #[test]
    fn text_scale_24pt_96dpi() {
        let fr = make_fr(96.0, 20.0, 10.0);
        // 24pt at 96dpi = 32px; scale = 32/20 = 1.6
        let s = fr.get_text_scale(24.0);
        assert!((s - 1.6).abs() < 1e-3, "expected 1.6, got {s}");
    }

    #[test]
    fn text_scale_12pt_144dpi() {
        let fr = make_fr(144.0, 20.0, 10.0);
        // 12pt at 144dpi = 24px; scale = 24/20 = 1.2
        let s = fr.get_text_scale(12.0);
        assert!((s - 1.2).abs() < 1e-3, "expected 1.2, got {s}");
    }

    #[test]
    fn text_scale_proportional_to_pt_size() {
        let fr = make_fr(96.0, 20.0, 10.0);
        let s12 = fr.get_text_scale(12.0);
        let s24 = fr.get_text_scale(24.0);
        assert!((s24 - s12 * 2.0).abs() < 1e-3);
    }

    #[test]
    fn text_scale_proportional_to_dpi() {
        let fr96 = make_fr(96.0, 20.0, 10.0);
        let fr192 = make_fr(192.0, 20.0, 10.0);
        let s96 = fr96.get_text_scale(12.0);
        let s192 = fr192.get_text_scale(12.0);
        assert!((s192 - s96 * 2.0).abs() < 1e-3);
    }

    #[test]
    fn text_scale_inversely_proportional_to_line_height() {
        let fr20 = make_fr(96.0, 20.0, 10.0);
        let fr40 = make_fr(96.0, 40.0, 10.0);
        let s20 = fr20.get_text_scale(12.0);
        let s40 = fr40.get_text_scale(12.0);
        assert!((s20 - s40 * 2.0).abs() < 1e-3);
    }

    // ---- get_width_em ---

    #[test]
    fn width_em_basic() {
        let fr = make_fr(96.0, 20.0, 10.0);
        assert!((fr.get_width_em(1.0) - 10.0).abs() < 1e-3);
    }

    #[test]
    fn width_em_scaled() {
        let fr = make_fr(96.0, 20.0, 10.0);
        assert!((fr.get_width_em(2.5) - 25.0).abs() < 1e-3);
    }

    #[test]
    fn width_em_zero_scale() {
        let fr = make_fr(96.0, 20.0, 10.0);
        assert!((fr.get_width_em(0.0) - 0.0).abs() < 1e-3);
    }

    // ---- get_line_height ---

    #[test]
    fn line_height_no_padding() {
        let fr = make_fr(96.0, 20.0, 10.0);
        assert!((fr.get_line_height(1.0, 0.0) - 20.0).abs() < 1e-3);
    }

    #[test]
    fn line_height_with_padding() {
        let fr = make_fr(96.0, 20.0, 10.0);
        // 20 * 1.0 + 4 * 2 = 28
        assert!((fr.get_line_height(1.0, 4.0) - 28.0).abs() < 1e-3);
    }

    #[test]
    fn line_height_scaled() {
        let fr = make_fr(96.0, 20.0, 10.0);
        // 20 * 2.0 = 40
        assert!((fr.get_line_height(2.0, 0.0) - 40.0).abs() < 1e-3);
    }

    #[test]
    fn line_height_scaled_with_padding() {
        let fr = make_fr(96.0, 20.0, 10.0);
        // 20 * 0.5 + 3 * 2 = 16
        assert!((fr.get_line_height(0.5, 3.0) - 16.0).abs() < 1e-3);
    }

    #[test]
    fn line_height_different_font() {
        let fr = make_fr(96.0, 30.0, 10.0);
        // 30 * 1.0 + 2 * 2 = 34
        assert!((fr.get_line_height(1.0, 2.0) - 34.0).abs() < 1e-3);
    }

    // ---- measure_text_width ---

    #[test]
    fn measure_empty() {
        let fr = make_fr_uniform(10.0);
        assert!((fr.measure_text_width("", 1.0) - 0.0).abs() < 1e-3);
    }

    #[test]
    fn measure_three_chars() {
        let fr = make_fr_uniform(10.0);
        assert!((fr.measure_text_width("abc", 1.0) - 30.0).abs() < 1e-3);
    }

    #[test]
    fn measure_tab_is_four_spaces() {
        let fr = make_fr_uniform(10.0);
        assert!((fr.measure_text_width("\tx", 1.0) - 50.0).abs() < 1e-3);
        assert!((fr.measure_text_width("\t\t", 2.0) - 160.0).abs() < 1e-3);
    }

    // ---- count_wrapped_lines ---

    #[test]
    fn wrap_single_line_fits() {
        let fr = make_fr_uniform(10.0);
        // "hello" = 5 chars * 10px = 50px, max 100px -> 1 line
        assert_eq!(fr.count_wrapped_lines("hello", 1.0, 100.0), 1);
    }

    #[test]
    fn wrap_two_words_wrap() {
        let fr = make_fr_uniform(10.0);
        // "hello world" = 11 chars * 10px = 110px, max 100px -> break at space -> 2 lines
        assert_eq!(fr.count_wrapped_lines("hello world", 1.0, 100.0), 2);
    }

    #[test]
    fn wrap_empty_text() {
        let fr = make_fr_uniform(10.0);
        assert_eq!(fr.count_wrapped_lines("", 1.0, 100.0), 1);
    }

    #[test]
    fn wrap_force_break_no_space() {
        let fr = make_fr_uniform(10.0);
        // "abcdefghijk" = 11 chars * 10px = 110px, max 100px, no space -> force break at 10 -> 2 lines
        assert_eq!(fr.count_wrapped_lines("abcdefghijk", 1.0, 100.0), 2);
    }

    #[test]
    fn wrap_three_lines() {
        let fr = make_fr_uniform(10.0);
        // 15 chars: "aaa bbb ccc ddd" = break at each space when max=50 (5 chars)
        // "aaa b" = 50px (fits exactly at 50), next...
        // Actually "aaa " = 40px, "aaa b" = 50px exactly -> does NOT exceed 50, so continues
        // "aaa bb" = 60px > 50 -> break at last space (after "aaa") -> "aaa", then "bbb ccc ddd"
        // "bbb c" = 50px, "bbb cc" = 60 > 50 -> break at space -> "bbb", then "ccc ddd"
        // "ccc d" = 50, "ccc dd" = 60 > 50 -> break at space -> "ccc", then "ddd"
        // Result: ["aaa", "bbb", "ccc", "ddd"] = 4 lines
        assert_eq!(fr.count_wrapped_lines("aaa bbb ccc ddd", 1.0, 50.0), 4);
    }

    // ---- wrap_lines_with_offsets ---

    #[test]
    fn wrap_offsets_empty() {
        let fr = make_fr_uniform(10.0);
        let result = fr.wrap_lines_with_offsets("", 1.0, 100.0);
        assert_eq!(result, vec![("".to_string(), 0)]);
    }

    #[test]
    fn wrap_offsets_single_line() {
        let fr = make_fr_uniform(10.0);
        // "hello" = 50px < 100px, fits on one line
        let result = fr.wrap_lines_with_offsets("hello", 1.0, 100.0);
        assert_eq!(result, vec![("hello".to_string(), 0)]);
    }

    #[test]
    fn wrap_offsets_two_words() {
        let fr = make_fr_uniform(10.0);
        // "hello world" = 110px > 100px → breaks at space after "hello"
        // second line "world" starts at byte offset 6 ("hello " = 6 bytes)
        let result = fr.wrap_lines_with_offsets("hello world", 1.0, 100.0);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], ("hello".to_string(), 0));
        assert_eq!(result[1], ("world".to_string(), 6));
    }

    #[test]
    fn wrap_offsets_force_break() {
        let fr = make_fr_uniform(10.0);
        // "abcdefghijk" = 11 chars, no spaces, max=100px → force-break after 10 chars
        let result = fr.wrap_lines_with_offsets("abcdefghijk", 1.0, 100.0);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].0, "abcdefghij");
        assert_eq!(result[0].1, 0);
        assert_eq!(result[1].0, "k");
        assert_eq!(result[1].1, 10);
    }

    #[test]
    fn wrap_offsets_newline_split() {
        let fr = make_fr_uniform(10.0);
        // Explicit newline → two lines, "def" starts at byte 4 ("abc\n")
        let result = fr.wrap_lines_with_offsets("abc\ndef", 1.0, 100.0);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], ("abc".to_string(), 0));
        assert_eq!(result[1], ("def".to_string(), 4));
    }

    #[test]
    fn wrap_offsets_keep_leading_indentation() {
        let fr = make_fr_uniform(10.0);
        // "  \tab" = 20 + 40 (tab) + 20 = 80px, fits, indentation and all.
        let result = fr.wrap_lines_with_offsets("  \tab", 1.0, 100.0);
        assert_eq!(result, vec![("  \tab".to_string(), 0)]);
        // "\tabcdefg" = 40 + 70 = 110px: the tab counts as four spaces, so
        // the force-break falls after "f" (100px), at byte 7.
        let result = fr.wrap_lines_with_offsets("\tabcdefg", 1.0, 100.0);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], ("\tabcdef".to_string(), 0));
        assert_eq!(result[1], ("g".to_string(), 7));
    }

    // ---- wrap_lines_with_offsets_hanging ---

    #[test]
    fn wrap_hanging_first_line_narrower() {
        let fr = make_fr_uniform(10.0);
        // first_width = 25px fits "aa" (20px) but not "aa " (30px); the wider
        // rest_width = 100px fits the remaining "bb cc dd" (80px) on one line.
        let result = fr.wrap_lines_with_offsets_hanging("aa bb cc dd", 1.0, 25.0, 100.0);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], ("aa".to_string(), 0));
        assert_eq!(result[1], ("bb cc dd".to_string(), 3));
    }

    #[test]
    fn wrap_hanging_equal_widths_matches_uniform() {
        let fr = make_fr_uniform(10.0);
        let hanging = fr.wrap_lines_with_offsets_hanging("hello world", 1.0, 100.0, 100.0);
        let uniform = fr.wrap_lines_with_offsets("hello world", 1.0, 100.0);
        assert_eq!(hanging, uniform);
    }

    // ---- line_segments ---

    #[test]
    fn line_segments_unwrapped_splits_only_on_newline() {
        let fr = make_fr_uniform(10.0);
        // 23 chars = 230px, far past 100px, but with `None` nothing wraps.
        let text = "aaa bbb ccc ddd eee fff";
        assert_eq!(fr.line_segments(text, 1.0, None), vec![(0, text.len(), 0)]);
        // Explicit newlines still break: "abc" then "def".
        assert_eq!(
            fr.line_segments("abc\ndef", 1.0, None),
            vec![(0, 3, 0), (4, 7, 4)],
        );
    }

    #[test]
    fn line_segments_wrapped_splits_long_text() {
        let fr = make_fr_uniform(10.0);
        // Same text as above, now wrapped at 100px (10 chars) per line.
        let text = "aaa bbb ccc ddd eee fff";
        let segs = fr.line_segments(text, 1.0, Some((100.0, 100.0)));
        assert!(segs.len() > 1, "long text must wrap, got {segs:?}");
        // Every segment slices `text` on char boundaries, and `char_start`
        // matches its `byte_start` — the highlight renderer maps character
        // match positions through these.
        for &(byte_start, byte_end, char_start) in &segs {
            assert!(text.is_char_boundary(byte_start));
            assert!(text.is_char_boundary(byte_end));
            assert_eq!(char_start, text[..byte_start].chars().count() as u32);
        }
        assert_eq!(segs[0].2, 0);
    }

    // ---- truncate_to_width / caret_window ---
    //
    // Every glyph is 10px wide at scale 1.0, so "abcde" is 50px and the
    // ellipsis costs one glyph.

    #[test]
    fn truncate_fits_borrows_unchanged() {
        let fr = make_fr_uniform(10.0);
        let out = fr.truncate_to_width("abcde", 1.0, 50.0);
        assert_eq!(out, "abcde");
        assert!(matches!(out, Cow::Borrowed(_)), "should not allocate");
    }

    #[test]
    fn truncate_cuts_and_appends_ellipsis() {
        let fr = make_fr_uniform(10.0);
        // 40px budget, minus 10px for the ellipsis, leaves room for 3 chars.
        assert_eq!(fr.truncate_to_width("abcdefgh", 1.0, 40.0), "abc\u{2026}");
    }

    #[test]
    fn truncate_empty_and_no_room() {
        let fr = make_fr_uniform(10.0);
        assert_eq!(fr.truncate_to_width("", 1.0, 0.0), "");
        // Not even the ellipsis fits.
        assert_eq!(fr.truncate_to_width("abc", 1.0, 5.0), "");
    }

    #[test]
    fn truncate_multibyte_cuts_on_char_boundary() {
        let fr = make_fr_uniform(10.0);
        // "héllo" is 6 bytes but 5 glyphs; a 40px budget keeps 3 of them.
        let out = fr.truncate_to_width("héllo", 1.0, 40.0);
        assert_eq!(out, "hél\u{2026}");
    }

    #[test]
    fn caret_window_fits_keeps_whole_text() {
        let fr = make_fr_uniform(10.0);
        let w = fr.caret_window("abcde", 3, 1.0, 100.0);
        assert_eq!(w.text, "abcde");
        assert_eq!(w.start, 0);
        assert!((w.text_dx - 0.0).abs() < 1e-3);
        assert!((w.caret_dx - 30.0).abs() < 1e-3, "got {}", w.caret_dx);
    }

    #[test]
    fn caret_window_caret_near_start_cuts_the_tail() {
        let fr = make_fr_uniform(10.0);
        // Caret at offset 1 still fits from the left, so only the tail goes.
        let w = fr.caret_window("abcdefghij", 1, 1.0, 50.0);
        assert_eq!(w.text, "abcd\u{2026}");
        assert_eq!(w.start, 0);
        assert!((w.caret_dx - 10.0).abs() < 1e-3);
    }

    #[test]
    fn caret_window_caret_at_end_elides_the_front() {
        let fr = make_fr_uniform(10.0);
        // 50px field, 10px ellipsis, so 4 chars before the caret stay visible.
        let w = fr.caret_window("abcdefghij", 10, 1.0, 50.0);
        assert!(w.text.starts_with('\u{2026}'), "got {:?}", w.text);
        assert_eq!(w.start, 6, "window should start at 'g'");
        assert!((w.text_dx - 10.0).abs() < 1e-3);
        assert!((w.caret_dx - 50.0).abs() < 1e-3, "got {}", w.caret_dx);
    }

    #[test]
    fn caret_window_offset_x_tracks_the_window() {
        let fr = make_fr_uniform(10.0);
        let src = "abcdefghij";
        let w = fr.caret_window(src, 10, 1.0, 50.0);
        // Offsets before the window clamp to its left edge...
        assert!((fr.window_offset_x(&w, src, 0, 1.0) - w.text_dx).abs() < 1e-3);
        // ...and the caret offset agrees with `caret_dx`.
        assert!((fr.window_offset_x(&w, src, 10, 1.0) - w.caret_dx).abs() < 1e-3);
    }

    #[test]
    fn caret_window_cursor_snaps_to_char_boundary() {
        let fr = make_fr_uniform(10.0);
        // Byte 1 is inside 'é' (2 bytes); it must snap back to 0, not panic.
        let w = fr.caret_window("é", 1, 1.0, 100.0);
        assert_eq!(w.text, "é");
        assert!((w.caret_dx - 0.0).abs() < 1e-3);
    }

    #[test]
    fn line_segments_wrapped_count_matches_reserved_lines() {
        let fr = make_fr_uniform(10.0);
        // The list renderer reserves height with `count_wrapped_lines` and then
        // draws `line_segments`; the two must never disagree.
        for text in [
            "hello",
            "hello world",
            "abcdefghijk",
            "aaa bbb ccc ddd",
            "a\nbb ccc dddd",
        ] {
            for width in [50.0_f32, 100.0] {
                assert_eq!(
                    fr.line_segments(text, 1.0, Some((width, width))).len(),
                    fr.count_wrapped_lines(text, 1.0, width),
                    "mismatch for {text:?} at {width}px",
                );
            }
        }
    }

    #[test]
    fn line_segments_handles_multibyte_chars() {
        let fr = make_fr_uniform(10.0);
        // The em-dash is 3 bytes; a break must not land inside it.
        let text = "open the view — a read-only list";
        let segs = fr.line_segments(text, 1.0, Some((100.0, 100.0)));
        assert!(segs.len() > 1);
        for &(byte_start, byte_end, char_start) in &segs {
            assert!(
                text.is_char_boundary(byte_start),
                "{byte_start} splits a char"
            );
            assert!(text.is_char_boundary(byte_end), "{byte_end} splits a char");
            assert_eq!(char_start, text[..byte_start].chars().count() as u32);
        }
    }

    // ---- dynamic atlas + fallback (real FreeType, no Vulkan) ---

    /// Build the same primary + fallback face chain the renderer uses, from
    /// the embedded fonts. Exercises the real `FT_New_Memory_Face` path, so a
    /// broken embed fails here rather than at startup.
    unsafe fn load_test_faces() -> (ft::FT_Library, Vec<ft::FT_Face>) {
        unsafe {
            let mut lib: ft::FT_Library = std::ptr::null_mut();
            assert_eq!(ft::FT_Init_FreeType(&mut lib), 0, "FreeType init failed");
            let mut faces = Vec::new();
            for bytes in std::iter::once(&fonts::PRIMARY).chain(fonts::FALLBACKS.iter()) {
                let mut face: ft::FT_Face = std::ptr::null_mut();
                if new_memory_face(lib, bytes, &mut face) == 0 {
                    assert_eq!(ft::FT_Set_Char_Size(face, 0, 64 * 64, 96, 96), 0);
                    faces.push(face);
                }
            }
            (lib, faces)
        }
    }

    /// Fallback is first face wins, so a text face claiming an icon's code point
    /// would draw some other glyph in its place. DejaVu Sans does claim parts of
    /// the private use area.
    #[test]
    fn the_list_icons_come_from_the_icon_face() {
        unsafe {
            let (lib, faces) = load_test_faces();
            let (icon_face, text_faces) = faces.split_last().expect("faces");
            for icon in [
                fonts::ICON_ARROW_RIGHT,
                fonts::ICON_ARROW_LEFT,
                fonts::ICON_DASH,
            ] {
                let cp = icon as ft::FT_ULong;
                assert_ne!(
                    ft::FT_Get_Char_Index(*icon_face, cp),
                    0,
                    "{cp:X} is no icon"
                );
                for face in text_faces {
                    assert_eq!(ft::FT_Get_Char_Index(*face, cp), 0, "{cp:X} in a text face");
                }
            }
            for face in faces {
                ft::FT_Done_Face(face);
            }
            ft::FT_Done_FreeType(lib);
        }
    }

    /// An icon has to sit in the middle of the letter after it. Bootstrap's glyphs
    /// ride high unless they are lowered, and the dash shows it most clearly.
    #[test]
    fn the_icons_sit_between_the_middle_of_a_small_letter_and_of_a_capital() {
        unsafe {
            let (lib, faces) = load_test_faces();
            let atlas_size = 1024u32;
            let mut atlas = vec![0u8; (atlas_size * atlas_size) as usize];
            let (mut px, mut py, mut rh) = (0i32, 0i32, 0i32);
            let mut glyph = |cp: u32| {
                rasterize_glyph(
                    &faces, &mut atlas, atlas_size, &mut px, &mut py, &mut rh, cp,
                )
                .expect("glyph")
            };
            let middle = |g: &GlyphInfo| g.bearing[1] - g.size[1] / 2.0;
            let small = middle(&glyph('x' as u32));
            let capital = middle(&glyph('H' as u32));
            for icon in [
                fonts::ICON_DASH,
                fonts::ICON_ARROW_RIGHT,
                fonts::ICON_ARROW_LEFT,
            ] {
                let at = middle(&glyph(icon as u32));
                assert!(
                    small <= at && at <= capital,
                    "{:X} at {at}, want between {small} and {capital}",
                    icon as u32
                );
            }
            for face in faces {
                ft::FT_Done_Face(face);
            }
            ft::FT_Done_FreeType(lib);
        }
    }

    /// Bold must not move anything: the renderer wraps and places text assuming so.
    #[test]
    fn bold_has_the_same_advance_as_regular() {
        unsafe {
            let (lib, faces) = load_test_faces();
            let mut bold: ft::FT_Face = std::ptr::null_mut();
            assert_eq!(new_memory_face(lib, fonts::PRIMARY_BOLD, &mut bold), 0);
            assert_eq!(ft::FT_Set_Char_Size(bold, 0, 64 * 64, 96, 96), 0);
            let advance = |face: ft::FT_Face, c: char| {
                assert_eq!(
                    ft::FT_Load_Char(face, c as ft::FT_ULong, ft::FT_LOAD_DEFAULT as ft::FT_Int32),
                    0
                );
                (*(*face).glyph).advance.x
            };
            for c in ['a', 'M', 'i', '.', ' ', 'é', 'Ж'] {
                assert_eq!(advance(bold, c), advance(faces[0], c), "{c}");
            }
            ft::FT_Done_Face(bold);
            for face in faces {
                ft::FT_Done_Face(face);
            }
            ft::FT_Done_FreeType(lib);
        }
    }

    /// Linear filtering reads half a texel past a glyph drawn at a fractional
    /// scale, so no glyph may touch another in the atlas, across or down. One
    /// glyph right under another drew the upper one's bottom row as a dash on
    /// top of the lower one (the list prefix's arrow at font scale 1.25).
    #[test]
    fn atlas_glyphs_never_touch_across_or_down() {
        unsafe {
            let (lib, faces) = load_test_faces();
            let atlas_size = 512u32;
            let mut atlas = vec![0u8; (atlas_size * atlas_size) as usize];
            let (mut px, mut py, mut rh) = (0i32, 0i32, 0i32);
            let texels = |uv: [f32; 2]| {
                (
                    (uv[0] * atlas_size as f32).round() as i32,
                    (uv[1] * atlas_size as f32).round() as i32,
                )
            };
            // Glyphs with ink on their bottom and top rows, enough for several shelves.
            let mut rects = Vec::new();
            for cp in "_MW█HE_MW█HE_MW█HE_MW█HE".chars().map(|c| c as u32).chain([
                fonts::ICON_ARROW_RIGHT as u32,
                fonts::ICON_ARROW_LEFT as u32,
            ]) {
                let g = rasterize_glyph(
                    &faces, &mut atlas, atlas_size, &mut px, &mut py, &mut rh, cp,
                )
                .expect("glyph");
                let (x0, y0) = texels(g.uv_min);
                let (x1, y1) = texels(g.uv_max);
                rects.push((cp, x0, y0, x1, y1));
            }
            assert!(py > 0, "the glyphs fit on one shelf, so nothing was tested");
            for (i, &(a, ax0, ay0, ax1, ay1)) in rects.iter().enumerate() {
                for &(b, bx0, by0, bx1, by1) in &rects[i + 1..] {
                    // Grown by the gap, two rects must still not overlap.
                    let apart = ax1 + ATLAS_GLYPH_GAP <= bx0
                        || bx1 + ATLAS_GLYPH_GAP <= ax0
                        || ay1 + ATLAS_GLYPH_GAP <= by0
                        || by1 + ATLAS_GLYPH_GAP <= ay0;
                    assert!(apart, "{a:X} and {b:X} touch in the atlas");
                }
            }
            for face in faces {
                ft::FT_Done_Face(face);
            }
            ft::FT_Done_FreeType(lib);
        }
    }

    /// The app's font has no italic, so `<i>` leans its own glyphs: the same
    /// advance, so nothing wraps differently, and the top further right, which
    /// makes an upright bar wider.
    #[test]
    fn italic_is_the_glyph_slanted() {
        unsafe {
            let (lib, faces) = load_test_faces();
            let atlas_size = 512u32;
            let mut atlas = vec![0u8; (atlas_size * atlas_size) as usize];
            let (mut px, mut py, mut rh) = (0i32, 0i32, 0i32);
            let mut draw = |oblique| {
                rasterize_glyph_as(
                    &faces, &mut atlas, atlas_size, &mut px, &mut py, &mut rh, '|' as u32, oblique,
                )
                .expect("glyph")
            };
            let upright = draw(false);
            let slanted = draw(true);
            assert_eq!(slanted.advance, upright.advance);
            assert!(
                slanted.size[0] > upright.size[0],
                "{:?} {:?}",
                slanted.size,
                upright.size
            );
            for face in faces {
                ft::FT_Done_Face(face);
            }
            ft::FT_Done_FreeType(lib);
        }
    }

    /// The atlas is shared and does not grow. After the app's ASCII, regular and
    /// bold, a page in three styled faces (regular, bold, italic) still fits
    /// ASCII and the accented letters of the four languages of each.
    #[test]
    fn three_styled_faces_fit_beside_the_app_font() {
        unsafe {
            let (lib, faces) = load_test_faces();
            let atlas_size = 1024u32;
            let mut atlas = vec![0u8; (atlas_size * atlas_size) as usize];
            let (mut px, mut py, mut rh) = (0i32, 0i32, 0i32);
            let mut bold: ft::FT_Face = std::ptr::null_mut();
            assert_eq!(new_memory_face(lib, fonts::PRIMARY_BOLD, &mut bold), 0);
            assert_eq!(ft::FT_Set_Char_Size(bold, 0, 64 * 64, 96, 96), 0);
            for face in [&faces[..], &[bold][..]] {
                for cp in WARMUP_RANGE {
                    rasterize_glyph(face, &mut atlas, atlas_size, &mut px, &mut py, &mut rh, cp)
                        .expect("app glyph");
                }
            }
            let mut styled = Vec::new();
            for bytes in [fonts::PRIMARY, fonts::PRIMARY_BOLD, fonts::FALLBACKS[0]] {
                let mut face: ft::FT_Face = std::ptr::null_mut();
                assert_eq!(new_memory_face(lib, bytes, &mut face), 0);
                let size = (STYLED_RASTER_PT * 64) as ft::FT_F26Dot6;
                assert_eq!(ft::FT_Set_Char_Size(face, 0, size, 96, 96), 0);
                styled.push(face);
            }
            for &face in &styled {
                let accents = "àáâäçèéêëîïôöùûüÀÉÈÇßœ€“”‘’–—…•";
                for cp in (32..127).chain(accents.chars().map(|c| c as u32)) {
                    let g = rasterize_glyph(
                        &[face],
                        &mut atlas,
                        atlas_size,
                        &mut px,
                        &mut py,
                        &mut rh,
                        cp,
                    )
                    .unwrap_or_else(|| panic!("styled glyph {cp:#x} did not fit"));
                    let g = styled_metrics(g, (*(*face).glyph).linearHoriAdvance);
                    assert!(g.advance > 0.0);
                }
            }
            assert!(
                py + rh < atlas_size as i32 * 15 / 16,
                "only {} of {atlas_size} rows left",
                atlas_size as i32 - py - rh
            );
            for face in faces.into_iter().chain(styled).chain([bold]) {
                ft::FT_Done_Face(face);
            }
            ft::FT_Done_FreeType(lib);
        }
    }

    /// A styled glyph is measured as if at the app font's size, by its own
    /// unhinted advance: DejaVu Sans Mono's 1233 units of 2048 at 64 points.
    #[test]
    fn a_styled_glyph_advances_by_the_fonts_own_width() {
        unsafe {
            let mut lib: ft::FT_Library = std::ptr::null_mut();
            assert_eq!(ft::FT_Init_FreeType(&mut lib), 0);
            let mut face: ft::FT_Face = std::ptr::null_mut();
            assert_eq!(new_memory_face(lib, fonts::PRIMARY, &mut face), 0);
            let size = (STYLED_RASTER_PT * 64) as ft::FT_F26Dot6;
            assert_eq!(ft::FT_Set_Char_Size(face, 0, size, 96, 96), 0);
            let mut atlas = vec![0u8; 512 * 512];
            let (mut px, mut py, mut rh) = (0i32, 0i32, 0i32);
            let g = rasterize_glyph(
                &[face],
                &mut atlas,
                512,
                &mut px,
                &mut py,
                &mut rh,
                'm' as u32,
            )
            .expect("m");
            let g = styled_metrics(g, (*(*face).glyph).linearHoriAdvance);
            let em_px = 64.0 * 96.0 / 72.0;
            let expected = em_px * sicompass_sdk::fonts::APP_FONT_ADVANCE;
            assert!(
                (g.advance - expected).abs() < 0.01,
                "{} != {expected}",
                g.advance
            );
            ft::FT_Done_Face(face);
            ft::FT_Done_FreeType(lib);
        }
    }

    #[test]
    fn dynamic_atlas_rasterizes_ascii_extended_and_fallback() {
        unsafe {
            let (lib, faces) = load_test_faces();
            assert!(
                !faces.is_empty(),
                "bundled test fonts not found under fonts/"
            );

            let atlas_size = 1024u32;
            let mut atlas = vec![0u8; (atlas_size * atlas_size) as usize];
            let (mut px, mut py, mut rh) = (0i32, 0i32, 0i32);

            // ASCII 'A' from the primary face: rasterized with a real bitmap.
            let a = rasterize_glyph(
                &faces, &mut atlas, atlas_size, &mut px, &mut py, &mut rh, 'A' as u32,
            );
            assert!(
                a.is_some_and(|g| g.size[0] > 0.0 && g.size[1] > 0.0),
                "ascii 'A' not rasterized"
            );

            // Box-drawing vertical bar and Greek alpha: codepoints outside
            // Latin-1, covered via the DejaVu fallback faces.
            let bar = rasterize_glyph(
                &faces, &mut atlas, atlas_size, &mut px, &mut py, &mut rh, 0x2502,
            );
            assert!(
                bar.is_some_and(|g| g.advance > 0.0),
                "box-drawing glyph missing"
            );
            let alpha = rasterize_glyph(
                &faces, &mut atlas, atlas_size, &mut px, &mut py, &mut rh, 0x03B1,
            );
            assert!(
                alpha.is_some_and(|g| g.size[0] > 0.0 && g.size[1] > 0.0),
                "Greek alpha missing"
            );

            // The shelf packer advances: each glyph lands at distinct UVs, and
            // coverage was actually blitted into the atlas.
            assert_ne!(
                a.unwrap().uv_min,
                alpha.unwrap().uv_min,
                "glyphs overlap in atlas"
            );
            assert!(
                atlas.iter().any(|&b| b != 0),
                "no coverage written to atlas"
            );

            for f in faces {
                ft::FT_Done_Face(f);
            }
            ft::FT_Done_FreeType(lib);
        }
    }

    #[test]
    fn color_atlas_rasterizes_emoji_to_rgba() {
        unsafe {
            let mut lib: ft::FT_Library = std::ptr::null_mut();
            assert_eq!(ft::FT_Init_FreeType(&mut lib), 0);
            let mut face: ft::FT_Face = std::ptr::null_mut();
            if new_memory_face(lib, fonts::COLOR_EMOJI, &mut face) != 0 {
                ft::FT_Done_FreeType(lib);
                panic!("embedded NotoColorEmoji.ttf could not be parsed");
            }
            assert!(
                (*face).num_fixed_sizes >= 1,
                "emoji font has no bitmap strike"
            );
            assert_eq!(ft::FT_Select_Size(face, 0), 0);
            let strike_ppem = (*(*face).size).metrics.y_ppem as f32;
            // Map the strike to a ~16px raster em (12pt @ 96dpi ≈ 16px).
            let strike_scale = (64.0 * 96.0 / 72.0) / strike_ppem;

            let atlas_size = 512u32;
            let mut atlas = vec![0u8; (atlas_size * atlas_size * 4) as usize];
            let (mut px, mut py, mut rh) = (0i32, 0i32, 0i32);

            // 😀 U+1F600 grinning face — a pictographic emoji.
            let g = rasterize_color_glyph(
                face,
                strike_scale,
                &mut atlas,
                atlas_size,
                AtlasPen {
                    pen_x: &mut px,
                    pen_y: &mut py,
                    row_height: &mut rh,
                },
                0x1F600,
            );
            assert!(
                g.is_some_and(|g| g.is_color && g.size[0] > 0.0 && g.size[1] > 0.0),
                "emoji not rasterized as a color glyph"
            );
            // The bitmap was scaled down toward the text size, not left at the
            // full strike resolution.
            assert!(
                g.unwrap().size[1] < strike_ppem,
                "emoji not scaled into text space"
            );
            // Color (non-alpha) channels were written, not just coverage.
            assert!(
                atlas
                    .chunks(4)
                    .any(|px| px[0] != 0 || px[1] != 0 || px[2] != 0),
                "no RGB color written to the emoji atlas"
            );

            ft::FT_Done_Face(face);
            ft::FT_Done_FreeType(lib);
        }
    }
}
