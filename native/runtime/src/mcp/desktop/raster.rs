//! Local screenshot comparison. Never resolve paths or start a desktop provider.
use super::{Result, RuntimeError, Sha256, Value, invalid, json};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::Digest;
use std::io::Cursor;

const MAX_FILE: usize = 8 * 1024 * 1024;
const MAX_PIXELS: usize = 16 * 1024 * 1024;

fn pair(req: &Value) -> Result<(&str, &str)> {
    match (
        req["baseline_base64"].as_str(),
        req["actual_base64"].as_str(),
        req["left_base64"].as_str(),
        req["right_base64"].as_str(),
    ) {
        (Some(a), Some(b), None, None) | (None, None, Some(a), Some(b)) => Ok((a, b)),
        _ => Err(invalid(
            "Supply exactly one pair of baseline_base64/actual_base64 or left_base64/right_base64",
        )),
    }
}

pub(super) fn validate(req: &Value) -> Result<()> {
    let (baseline, actual) = pair(req)?;
    for data in [baseline, actual] {
        if data.len() > MAX_FILE.div_ceil(3) * 4 {
            return Err(RuntimeError::Limit("PNG exceeds 8 MiB".into()));
        }
        if !data.len().is_multiple_of(4) || !data.starts_with("iVBORw0KGgo") {
            return Err(invalid("Supply a base64-encoded PNG"));
        }
    }
    Ok(())
}

struct Raster {
    metadata: Value,
    width: usize,
    height: usize,
    channels: usize,
    data: Vec<u8>,
}

impl Raster {
    fn read(encoded: &str) -> Result<Self> {
        let malformed = || invalid("Invalid or unsupported PNG screenshot");
        let huge = || RuntimeError::Limit("PNG exceeds screenshot decoding limits".into());
        let bytes = STANDARD.decode(encoded).map_err(|_| malformed())?;
        if bytes.len() > MAX_FILE {
            return Err(huge());
        }
        let mut decoder = png::Decoder::new(Cursor::new(bytes.as_slice()));
        decoder.set_limits(png::Limits {
            bytes: 32 * 1024 * 1024,
        });
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().map_err(|_| malformed())?;
        let info = reader.info();
        if info.animation_control.is_some() {
            return Err(invalid("Supply a single-frame PNG"));
        }
        let (width, height) = (info.width as usize, info.height as usize);
        if width > 16384 || height > 16384 || width * height > MAX_PIXELS {
            return Err(huge());
        }
        let size = reader
            .output_buffer_size()
            .filter(|n| *n <= 4 * MAX_PIXELS)
            .ok_or_else(huge)?;
        let mut data = vec![0; size];
        let frame = reader.next_frame(&mut data).map_err(|_| malformed())?;
        reader.finish().map_err(|_| malformed())?;
        let channels = frame.color_type.samples();
        if frame.bit_depth != png::BitDepth::Eight
            || frame.color_type == png::ColorType::Indexed
            || frame.buffer_size() != size
            || width * height * channels != size
        {
            return Err(malformed());
        }
        let metadata = json!({"bytes":bytes.len(), "sha256":hex::encode(Sha256::digest(&bytes)), "width":width, "height":height});
        Ok(Self {
            metadata,
            width,
            height,
            channels,
            data,
        })
    }

    fn pixels(&self) -> impl Iterator<Item = [u8; 4]> {
        self.data
            .chunks_exact(self.channels)
            .map(|sample| match *sample {
                [y] => [y, y, y, 255],
                [y, a] => [y, y, y, a],
                [r, g, b] => [r, g, b, 255],
                [r, g, b, a] => [r, g, b, a],
                _ => unreachable!("PNG decoder returned unsupported sample count"),
            })
    }
}

pub(super) fn compare(req: &Value, ensure_live: impl Fn() -> Result<()>) -> Result<Value> {
    validate(req)?;
    let (left, right) = pair(req)?;
    ensure_live()?;
    let baseline = Raster::read(left)?;
    ensure_live()?;
    let actual = Raster::read(right)?;
    ensure_live()?;
    let tolerance = req["tolerance"].as_u64().unwrap_or(0) as u8;
    let (width, height) = (baseline.width, baseline.height);
    let same_size = (width, height) == (actual.width, actual.height);
    // Keep the legacy byte-identity result separate from visual equality.
    let mut output = json!({
        "executed":true, "baseline":baseline.metadata, "actual":actual.metadata,
        "equal":baseline.metadata["sha256"] == actual.metadata["sha256"],
        "sameSize":same_size, "comparison":"RGBA8", "tolerance":tolerance,
        "pixelEqual":false, "withinTolerance":false,
    });
    if !same_size {
        output["reason"] = json!("DIMENSION_MISMATCH");
        return Ok(output);
    }
    let mut changed = 0usize;
    let mut maximum = 0u8;
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for (index, (a, b)) in baseline.pixels().zip(actual.pixels()).enumerate() {
        if index.is_multiple_of(65536) {
            ensure_live()?;
        }
        let delta = a
            .into_iter()
            .zip(b)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        maximum = maximum.max(delta);
        if delta > tolerance {
            changed += 1;
            let (x, y) = (index % width, index / width);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    output["pixelEqual"] = json!(maximum == 0);
    output["withinTolerance"] = json!(changed == 0);
    output["maxChannelDelta"] = json!(maximum);
    output["changedPixels"] = json!(changed);
    output["changedRatio"] = json!(changed as f64 / (width * height) as f64);
    output["changedBounds"] = if changed == 0 {
        Value::Null
    } else {
        json!({"x":left, "y":top, "width":right-left, "height":bottom-top})
    };
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screenshot(color: png::ColorType, width: u32, height: u32, pixels: &[u8]) -> String {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        STANDARD.encode(bytes)
    }

    #[test]
    fn compares_rgba_pixels_and_distinguishes_exact_file_identity() -> Result<()> {
        let mono = screenshot(png::ColorType::Grayscale, 2, 2, &[1, 2, 3, 4]);
        let rgb = screenshot(
            png::ColorType::Rgb,
            2,
            2,
            &[1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4],
        );
        let same = compare(
            &json!({"baseline_base64":mono,"actual_base64":mono}),
            || Ok(()),
        )?;
        assert_eq!(same["equal"], true);
        let same_pixels = compare(&json!({"left_base64":mono,"right_base64":rgb}), || Ok(()))?;
        assert_eq!(same_pixels["equal"], false);
        assert_eq!(same_pixels["pixelEqual"], true);
        assert!(same_pixels["changedBounds"].is_null());
        let diff = screenshot(png::ColorType::Grayscale, 2, 2, &[1, 2, 3, 16]);
        let mut input = json!({"baseline_base64":mono,"actual_base64":diff});
        let changed = compare(&input, || Ok(()))?;
        assert_eq!(changed["changedPixels"], 1);
        assert_eq!(changed["changedRatio"], 0.25);
        assert_eq!(
            changed["changedBounds"],
            json!({"x":1,"y":1,"width":1,"height":1})
        );
        input["tolerance"] = json!(12);
        let allowed = compare(&input, || Ok(()))?;
        assert_eq!(allowed["pixelEqual"], false);
        assert_eq!(allowed["withinTolerance"], true);
        Ok(())
    }

    #[test]
    fn rejects_corrupt_or_ambiguous_sources_and_never_rescales() -> Result<()> {
        let a = screenshot(png::ColorType::Rgba, 1, 1, &[0; 4]);
        let b = screenshot(png::ColorType::Rgba, 1, 2, &[0; 8]);
        let mut pair = json!({"baseline_base64":a,"actual_base64":b});
        let result = compare(&pair, || Ok(()))?;
        assert_eq!(result["reason"], "DIMENSION_MISMATCH");
        assert!(result.get("changedPixels").is_none());
        assert!(compare(&pair, || Err(RuntimeError::Unavailable)).is_err());
        pair["left_base64"] = json!(a);
        assert!(compare(&pair, || Ok(())).is_err());
        assert!(
            compare(
                &json!({"left_base64":a,"right_base64":"iVBORw0KGgo="}),
                || Ok(())
            )
            .is_err()
        );
        Ok(())
    }
}
