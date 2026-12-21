use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};

/// Largest .cube size we accept. Kept in sync with the shader atlas layout
/// (`size * size` texels wide, `size` texels tall).
pub const MAX_SIZE: u32 = 64;

/// A parsed 3D color lookup table in the Adobe `.cube` layout.
///
/// Entries are stored in file order: red varies fastest, then green, then blue.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorLut {
    pub size: u32,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub data: Vec<[f32; 3]>,
}

impl ColorLut {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("error reading color LUT {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("error parsing color LUT {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut size = None;
        let mut domain_min = [0.0f32; 3];
        let mut domain_max = [1.0f32; 3];
        let mut data = Vec::new();

        for (index, raw) in text.lines().enumerate() {
            let line_no = index + 1;
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }

            let mut parts = line.split_whitespace();
            let first = parts.next().unwrap();
            match first {
                "TITLE" => {}
                "LUT_1D_SIZE" => bail!("line {line_no}: 1D LUTs are not supported"),
                "LUT_3D_SIZE" => {
                    let value = parts
                        .next()
                        .with_context(|| format!("line {line_no}: missing LUT_3D_SIZE value"))?;
                    let parsed: u32 = value.parse().with_context(|| {
                        format!("line {line_no}: invalid LUT_3D_SIZE {value:?}")
                    })?;
                    if parts.next().is_some() {
                        bail!("line {line_no}: extra values after LUT_3D_SIZE");
                    }
                    if !(2..=MAX_SIZE).contains(&parsed) {
                        bail!(
                            "line {line_no}: LUT_3D_SIZE {parsed} outside supported range 2..={MAX_SIZE}"
                        );
                    }
                    if size.replace(parsed).is_some() {
                        bail!("line {line_no}: duplicate LUT_3D_SIZE");
                    }
                }
                "DOMAIN_MIN" => {
                    domain_min = parse_triplet(parts, line_no, "DOMAIN_MIN")?;
                }
                "DOMAIN_MAX" => {
                    domain_max = parse_triplet(parts, line_no, "DOMAIN_MAX")?;
                }
                "LUT_3D_INPUT_RANGE" => {
                    let min = parse_one(parts.next(), line_no, "LUT_3D_INPUT_RANGE")?;
                    let max = parse_one(parts.next(), line_no, "LUT_3D_INPUT_RANGE")?;
                    if parts.next().is_some() {
                        bail!("line {line_no}: extra values after LUT_3D_INPUT_RANGE");
                    }
                    domain_min = [min; 3];
                    domain_max = [max; 3];
                }
                _ => {
                    let r = parse_one(Some(first), line_no, "LUT entry")?;
                    let g = parse_one(parts.next(), line_no, "LUT entry")?;
                    let b = parse_one(parts.next(), line_no, "LUT entry")?;
                    if parts.next().is_some() {
                        bail!("line {line_no}: extra values after LUT entry");
                    }
                    for value in [r, g, b] {
                        if !value.is_finite() {
                            bail!("line {line_no}: non-finite LUT entry");
                        }
                    }
                    data.push([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]);
                }
            }
        }

        let size = size.context("missing LUT_3D_SIZE")?;
        let expected = (size as usize).pow(3);
        if data.len() != expected {
            bail!(
                "expected {expected} LUT entries for size {size}, got {}",
                data.len()
            );
        }
        for channel in 0..3 {
            if !domain_min[channel].is_finite() || !domain_max[channel].is_finite() {
                bail!("non-finite LUT domain");
            }
            if domain_max[channel] <= domain_min[channel] {
                bail!("LUT domain maximum must be greater than minimum");
            }
        }

        Ok(Self {
            size,
            domain_min,
            domain_max,
            data,
        })
    }
}

fn parse_one(token: Option<&str>, line_no: usize, what: &str) -> Result<f32> {
    let token = token.ok_or_else(|| anyhow::anyhow!("line {line_no}: missing {what} value"))?;
    token
        .parse::<f32>()
        .with_context(|| format!("line {line_no}: invalid {what} value {token:?}"))
}

fn parse_triplet<'a>(
    mut parts: impl Iterator<Item = &'a str>,
    line_no: usize,
    what: &str,
) -> Result<[f32; 3]> {
    let r = parse_one(parts.next(), line_no, what)?;
    let g = parse_one(parts.next(), line_no, what)?;
    let b = parse_one(parts.next(), line_no, what)?;
    if parts.next().is_some() {
        bail!("line {line_no}: extra values after {what}");
    }
    Ok([r, g, b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cube_order_and_domain() {
        let text = "\
TITLE \"tiny\"
LUT_3D_SIZE 2
DOMAIN_MIN 0 0 0
DOMAIN_MAX 1 1 1
0 0 0
1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
";
        let lut = ColorLut::parse(text).unwrap();
        assert_eq!(lut.size, 2);
        assert_eq!(lut.data[1], [1.0, 0.0, 0.0]);
        assert_eq!(lut.data[2], [0.0, 1.0, 0.0]);
        assert_eq!(lut.data[4], [0.0, 0.0, 1.0]);
        assert_eq!(lut.data[7], [1.0, 1.0, 1.0]);
    }

    #[test]
    fn rejects_wrong_count_and_1d() {
        assert!(ColorLut::parse("LUT_3D_SIZE 2\n0 0 0\n").is_err());
        assert!(ColorLut::parse("LUT_1D_SIZE 2\n0 0 0\n1 1 1\n").is_err());
        assert!(ColorLut::parse("0 0 0\n").is_err());
    }
}
