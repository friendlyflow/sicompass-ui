//! From the colours people write to the ones the shaders work in.
//!
//! A colour in the palette, a stylesheet or a plugin's drawing is sRGB, already
//! encoded for a screen. The swapchain's format is sRGB too, so the GPU encodes
//! whatever a shader puts out. A colour must therefore be turned into linear light
//! on its way in, or it is encoded twice and shows too light. Pictures need nothing:
//! their textures are declared sRGB and the GPU converts them as it reads them.

fn decode(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn encode(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// `0xRRGGBBAA` as the linear RGBA the shaders and the clear colour take. The alpha is
/// a share and not a colour, so it is only scaled to 0 to 1.
pub fn to_linear(color: u32) -> [f32; 4] {
    let [r, g, b, a] = crate::rectangle::rgba(color);
    [decode(r), decode(g), decode(b), a]
}

/// A texel whose alpha was multiplied into its sRGB bytes (as FreeType gives an emoji),
/// for an sRGB texture blended as premultiplied: what the GPU reads back has the alpha
/// multiplied into the linear light instead, so soft edges do not darken.
pub(crate) fn premultiply_in_linear([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if a == 0 || a == 255 {
        return [r, g, b, a];
    }
    let alpha = f32::from(a) / 255.0;
    let channel = |c: u8| {
        let plain = (f32::from(c) / f32::from(a)).min(1.0);
        (encode(decode(plain) * alpha) * 255.0).round() as u8
    };
    [channel(r), channel(g), channel(b), a]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an sRGB swapchain shows for a shader's opaque output.
    fn shown(color: u32) -> u32 {
        let [r, g, b, a] = to_linear(color);
        let byte = |v: f32| (encode(v) * 255.0).round() as u8;
        u32::from_be_bytes([byte(r), byte(g), byte(b), (a * 255.0).round() as u8])
    }

    #[test]
    fn a_colour_shows_as_it_is_written() {
        for byte in 0..=255u8 {
            let grey = u32::from_be_bytes([byte, byte, byte, 0xFF]);
            assert_eq!(shown(grey), grey);
        }
        for color in [0xC0ECB8FF, 0x267AFFFF, 0x11223380] {
            assert_eq!(shown(color), color);
        }
    }

    #[test]
    fn the_alpha_is_not_a_colour() {
        assert_eq!(to_linear(0xFFFFFF80)[3], 128.0 / 255.0);
    }

    #[test]
    fn a_soft_edge_keeps_its_colour() {
        // Half covered (0.5 of 0xC0ECB8, premultiplied), read back by an sRGB texture.
        let [r, g, b, a] = premultiply_in_linear([96, 118, 92, 128]);
        assert_eq!(a, 128);
        let alpha = 128.0 / 255.0;
        let want = to_linear(0xC0ECB8FF);
        for (got, want) in [r, g, b].into_iter().zip(want) {
            assert!((decode(f32::from(got) / 255.0) / alpha - want).abs() < 0.02);
        }
        assert_eq!(premultiply_in_linear([1, 2, 3, 255]), [1, 2, 3, 255]);
        assert_eq!(premultiply_in_linear([0, 0, 0, 0]), [0, 0, 0, 0]);
    }
}
