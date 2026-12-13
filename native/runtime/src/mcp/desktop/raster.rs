//! Local screenshot comparison. Never resolve paths or start a desktop provider.
use super::{Result, RuntimeError, Sha256, Value, invalid, json};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::Digest;
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::Mutex,
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_FILE: usize = 8 * 1024 * 1024;
const MAX_PIXELS: usize = 16 * 1024 * 1024;
const REFERENCE_TTL: Duration = Duration::from_secs(120);

struct Screenshot {
    id: Uuid,
    owner: String,
    png: Zeroizing<String>,
    expires: Instant,
}

static REFERENCES: Mutex<VecDeque<Screenshot>> = Mutex::new(VecDeque::new());

pub(super) fn reference(owner: String, mut capture: Value) -> Result<Value> {
    if capture["unchanged"] == true {
        return Ok(capture);
    }
    let Some(Value::String(png)) = capture
        .as_object_mut()
        .and_then(|v| v.remove("data_base64"))
    else {
        return Err(RuntimeError::Unavailable);
    };
    if png.len() > MAX_FILE.div_ceil(3) * 4 {
        return Err(RuntimeError::Limit("PNG exceeds 8 MiB".into()));
    }
    let id = Uuid::new_v4();
    let expires_at = (OffsetDateTime::now_utc() + REFERENCE_TTL)
        .format(&Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)?;
    let expires = Instant::now() + REFERENCE_TTL;
    let mut cache = REFERENCES.lock().map_err(|_| RuntimeError::Unavailable)?;
    while cache.len() >= 4 {
        cache.pop_front();
    }
    cache.push_back(Screenshot {
        id,
        owner,
        png: Zeroizing::new(png),
        expires,
    });
    tokio::spawn(async move {
        tokio::time::sleep_until(expires.into()).await;
        if let Ok(mut cache) = REFERENCES.lock() {
            cache.retain(|entry| entry.expires > Instant::now());
        }
    });
    capture["screenshotId"] = json!(id.to_string());
    capture["expiresAt"] = json!(expires_at);
    capture["ttlSeconds"] = json!(REFERENCE_TTL.as_secs());
    Ok(capture)
}

fn reference_ids(req: &Value) -> Result<(Uuid, Uuid)> {
    let parse = |key: &str| req[key].as_str().and_then(|s| Uuid::parse_str(s).ok());
    match (parse("baselineId"), parse("actualId")) {
        (Some(a), Some(b)) if a != b => Ok((a, b)),
        _ => Err(invalid("Supply two different screenshot IDs")),
    }
}

fn take_references(owner: &str, req: &Value) -> Result<(Zeroizing<String>, Zeroizing<String>)> {
    let (baseline_id, actual_id) = reference_ids(req)?;
    let mut cache = REFERENCES.lock().map_err(|_| RuntimeError::Unavailable)?;
    let now = Instant::now();
    let find = |id: Uuid, key: &str| {
        cache.iter().position(|entry| entry.owner == owner && entry.expires > now && entry.id == id)
            .ok_or_else(|| RuntimeError::Conflict(format!(
                "{key} expired, consumed or unavailable. Neither image was consumed by this request. Use the same session and workspaceId as both captures, before the earlier expiresAt."
            )))
    };
    let a = find(baseline_id, "baselineId")?;
    let b = find(actual_id, "actualId")?;
    let actual = cache.remove(b).ok_or(RuntimeError::Unavailable)?;
    let baseline = cache
        .remove(if a > b { a - 1 } else { a })
        .ok_or(RuntimeError::Unavailable)?;
    Ok((baseline.png, actual.png))
}

pub(super) fn compare_request(ctx: &super::Interaction<'_>, req: &Value) -> Result<Value> {
    if req["baselineId"].is_null() {
        return compare(req, || ctx.ensure_live());
    }
    ctx.ensure_live()?;
    let (left, right) = take_references(&ctx.owner()?, req)?;
    compare_images(&left, &right, req, || ctx.ensure_live())
}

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
    if !req["baselineId"].is_null() || !req["actualId"].is_null() {
        if [
            "baseline_base64",
            "actual_base64",
            "left_base64",
            "right_base64",
        ]
        .iter()
        .any(|k| !req[*k].is_null())
        {
            return Err(invalid(
                "Supply two different screenshot IDs without PNG data",
            ));
        }
        reference_ids(req)?;
        return Ok(());
    }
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

fn animation(frames: &[(Raster, u16)]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let first = &frames.first().ok_or(RuntimeError::Unavailable)?.0;
    let mut encoder = png::Encoder::new(&mut bytes, first.width as u32, first.height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .set_animated(frames.len() as u32, 1)
        .map_err(|_| RuntimeError::Unavailable)?;
    let mut writer = encoder
        .write_header()
        .map_err(|_| RuntimeError::Unavailable)?;
    for (frame, delay) in frames {
        if frame.width != first.width || frame.height != first.height {
            return Err(RuntimeError::Conflict(
                "The recorded window changed size".into(),
            ));
        }
        writer
            .set_frame_delay(*delay, 1000)
            .map_err(|_| RuntimeError::Unavailable)?;
        let pixels: Vec<_> = frame.pixels().flatten().collect();
        writer
            .write_image_data(&pixels)
            .map_err(|_| RuntimeError::Unavailable)?;
    }
    writer.finish().map_err(|_| RuntimeError::Unavailable)?;
    Ok(bytes)
}

pub(super) fn record(ctx: &super::Interaction<'_>, req: &Value) -> Result<Value> {
    use crate::file_edit::{self, operations};
    use std::{
        path::Path,
        time::{Duration, Instant},
    };
    let files = &ctx.host.files;
    let output = req["output_path"]
        .as_str()
        .ok_or(RuntimeError::Unavailable)?;
    if file_edit::protected_path(output) {
        return Err(invalid("Choose a new project PNG"));
    }
    let path = operations::path_in_project(files, Path::new(output))?;
    operations::destination_free(files, &path)?;
    let count = req["frames"].as_u64().ok_or(RuntimeError::Unavailable)?;
    let interval = req["interval_ms"]
        .as_u64()
        .ok_or(RuntimeError::Unavailable)?;
    let target = json!({"window_id":req["window_id"]});
    let mut frames: Vec<(Raster, u16)> = Vec::new();
    let mut last = None::<Instant>;
    let mut bounds = None;
    for _ in 0..count {
        ctx.ensure_live()?;
        ctx.check("capture_screenshot", &target)?;
        if let Some(prev) = last {
            std::thread::sleep(Duration::from_millis(interval).saturating_sub(prev.elapsed()));
        }
        let image = super::insights::run(ctx, "capture_screenshot", &target)?;
        let now = Instant::now();
        if let Some(prev) = last
            && let Some(frame) = frames.last_mut()
        {
            frame.1 = now.duration_since(prev).as_millis().clamp(1, 65535) as u16;
        }
        last = Some(now);
        if bounds.as_ref().is_some_and(|b| b != &image["windowBounds"]) {
            return Err(RuntimeError::Conflict("The recorded window moved".into()));
        }
        bounds = Some(image["windowBounds"].clone());
        let frame = Raster::read(
            image["data_base64"]
                .as_str()
                .ok_or(RuntimeError::Unavailable)?,
        )?;
        if frame.width * frame.height * 4 * count as usize > 64 * 1024 * 1024 {
            return Err(RuntimeError::Limit(
                "Reduce the frame count or window size".into(),
            ));
        }
        frames.push((frame, interval as u16));
    }
    let bytes = animation(&frames)?;
    if bytes.len() > 32 * 1024 * 1024 {
        return Err(RuntimeError::Limit("Recording exceeds 32 MiB".into()));
    }
    ctx.ensure_live()?;
    ctx.host.admit(
        "write_file",
        &serde_json::Map::from_iter([("path".into(), json!(output))]),
    )?;
    operations::publish_document(files, &path, &bytes)?;
    Ok(
        json!({"path":path,"frames":count,"format":"apng","bytes":bytes.len(),"sha256":hex::encode(Sha256::digest(&bytes))}),
    )
}

pub(super) fn compare(req: &Value, ensure_live: impl Fn() -> Result<()>) -> Result<Value> {
    validate(req)?;
    let (left, right) = pair(req)?;
    compare_images(left, right, req, ensure_live)
}

fn compare_images(
    left: &str,
    right: &str,
    req: &Value,
    ensure_live: impl Fn() -> Result<()>,
) -> Result<Value> {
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

    #[test]
    fn recording_writes_decodable_frames_and_rejects_resize() {
        let sample = |luma| Raster {
            metadata: Value::Null,
            width: 1,
            height: 1,
            channels: 1,
            data: vec![luma],
        };
        let mut frames = [(sample(12), 250), (sample(42), 500)];
        let bytes = animation(&frames).unwrap();
        let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        assert_eq!(reader.info().animation_control.unwrap().num_frames, 2);
        let mut pixel = [0; 4];
        for value in [12, 42] {
            reader.next_frame(&mut pixel).unwrap();
            assert_eq!(pixel, [value, value, value, 255]);
        }
        frames[1].0.width = 2;
        assert!(animation(&frames).is_err());
    }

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

    #[tokio::test]
    async fn references_are_one_use_bounded_and_owner_scoped() -> Result<()> {
        let save = |luma| {
            let image = screenshot(png::ColorType::Grayscale, 1, 1, &[luma]);
            let saved = reference("alice".into(), json!({"data_base64":image}))?;
            assert!(saved.get("data_base64").is_none());
            assert_eq!(saved["ttlSeconds"], REFERENCE_TTL.as_secs());
            assert!(OffsetDateTime::parse(saved["expiresAt"].as_str().unwrap(), &Rfc3339).is_ok());
            Ok::<_, RuntimeError>(saved["screenshotId"].clone())
        };
        let first = save(1)?;
        let second = save(2)?;
        let alternate = first.as_str().unwrap().replace('-', "").to_uppercase();
        let duplicate = json!({"baselineId":first,"actualId":alternate});
        assert!(validate(&duplicate).is_err());
        assert!(take_references("alice", &duplicate).is_err());
        let mut req = json!({"baselineId":second,"actualId":alternate});
        validate(&req)?;
        assert!(take_references("bob", &req).is_err());
        let missing = json!({"baselineId":second,"actualId":Uuid::new_v4().to_string()});
        assert!(
            matches!(take_references("alice", &missing), Err(RuntimeError::Conflict(m)) if m.contains("actualId"))
        );
        let (a, b) = take_references("alice", &req)?;
        assert_eq!(Raster::read(&a)?.data, [2]);
        assert_eq!(compare_images(&a, &b, &req, || Ok(()))?["changedPixels"], 1);
        assert!(
            matches!(take_references("alice", &req), Err(RuntimeError::Conflict(m)) if m.contains("baselineId"))
        );
        req["actualId"] = second.clone();
        assert!(validate(&req).is_err());
        req["actualId"] = Value::Null;
        assert!(validate(&req).is_err());
        req["baselineId"] = save(1)?;
        for _ in 0..3 {
            save(2)?;
        }
        req["actualId"] = save(3)?;
        assert!(take_references("alice", &req).is_err());
        req["baselineId"] = save(4)?;
        REFERENCES.lock().unwrap().back_mut().unwrap().expires = Instant::now();
        assert!(take_references("alice", &req).is_err());
        req["left_base64"] = json!("mix");
        assert!(validate(&req).is_err());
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
