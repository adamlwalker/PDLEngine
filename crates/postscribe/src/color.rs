//! Device color conversion. Managed ICC profiles are a later layer.
//! Device CMYK uses the standard undercolor equation.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    DeviceGray,
    DeviceRgb,
    DeviceCmyk,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const WHITE: Self = Self { r: 255, g: 255, b: 255, a: 255 };
    pub const TRANSPARENT: Self = Self { r: 0, g: 0, b: 0, a: 0 };

    pub fn to_bytes(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

fn u8_from_unit(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub fn device_to_rgba(space: ColorSpace, samples: &[f64], alpha: f64) -> Rgba {
    let a = u8_from_unit(alpha);
    match space {
        ColorSpace::DeviceGray => {
            let y = u8_from_unit(samples.first().copied().unwrap_or(0.0));
            Rgba { r: y, g: y, b: y, a }
        }
        ColorSpace::DeviceRgb => Rgba {
            r: u8_from_unit(samples.first().copied().unwrap_or(0.0)),
            g: u8_from_unit(samples.get(1).copied().unwrap_or(0.0)),
            b: u8_from_unit(samples.get(2).copied().unwrap_or(0.0)),
            a,
        },
        ColorSpace::DeviceCmyk => {
            let c = samples.first().copied().unwrap_or(0.0).clamp(0.0, 1.0);
            let m = samples.get(1).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            let y = samples.get(2).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            let k = samples.get(3).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            Rgba {
                r: u8_from_unit((1.0 - c) * (1.0 - k)),
                g: u8_from_unit((1.0 - m) * (1.0 - k)),
                b: u8_from_unit((1.0 - y) * (1.0 - k)),
                a,
            }
        }
    }
}

/// Separable PDF blend of two straight 0..1 channels. `src` and `dst` are colors.
pub fn blend_channel(mode: BlendMode, src: f64, dst: f64) -> f64 {
    let (s, d) = (src.clamp(0.0, 1.0), dst.clamp(0.0, 1.0));
    match mode {
        BlendMode::Normal => s,
        BlendMode::Multiply => s * d,
        BlendMode::Screen => s + d - s * d,
        BlendMode::Overlay => {
            if d <= 0.5 { 2.0 * s * d } else { 1.0 - 2.0 * (1.0 - s) * (1.0 - d) }
        }
        BlendMode::Darken => s.min(d),
        BlendMode::Lighten => s.max(d),
        BlendMode::ColorDodge => {
            if s >= 1.0 { 1.0 } else { (d / (1.0 - s)).min(1.0) }
        }
        BlendMode::ColorBurn => {
            if s <= 0.0 { 0.0 } else { 1.0 - ((1.0 - d) / s).min(1.0) }
        }
        BlendMode::HardLight => {
            if s <= 0.5 { 2.0 * s * d } else { 1.0 - 2.0 * (1.0 - s) * (1.0 - d) }
        }
        BlendMode::SoftLight => {
            if s <= 0.5 {
                d - (1.0 - 2.0 * s) * d * (1.0 - d)
            } else {
                let g = if d <= 0.25 {
                    ((16.0 * d - 12.0) * d + 4.0) * d
                } else {
                    d.sqrt()
                };
                d + (2.0 * s - 1.0) * (g - d)
            }
        }
        BlendMode::Difference => (s - d).abs(),
        BlendMode::Exclusion => s + d - 2.0 * s * d,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_device_color() {
        crate::covers!("FG12-REQ-001", "FG11-REQ-010");
    }

    #[test]
    fn gray_and_cmyk_black() {
        let g = device_to_rgba(ColorSpace::DeviceGray, &[0.0], 1.0);
        assert_eq!(g.to_bytes(), [0, 0, 0, 255]);
        let k = device_to_rgba(ColorSpace::DeviceCmyk, &[0.0, 0.0, 0.0, 1.0], 1.0);
        assert_eq!(k.to_bytes(), [0, 0, 0, 255]);
        let red = device_to_rgba(ColorSpace::DeviceRgb, &[1.0, 0.0, 0.0], 1.0);
        assert_eq!(red.r, 255);
        assert_eq!(blend_channel(BlendMode::Multiply, 1.0, 0.5), 0.5);
    }
}
