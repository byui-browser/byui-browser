//! `createImageBitmap()` and the `ImageBitmap` interface.
//!
//! `createImageBitmap(source[, sx, sy, sw, sh][, options])` returns a promise
//! for an `ImageBitmap` with `width`, `height` (device-independent pixels of
//! the cropped, optionally resized image) and `close()`. Supported sources:
//!
//! - `Blob`: decoded with the `image` crate (PNG, JPEG, GIF, WebP, BMP, ICO).
//!   Undecodable data, including SVG, rejects with `InvalidStateError`.
//! - `ImageBitmap`: copied (a closed bitmap rejects with `InvalidStateError`).
//! - `HTMLImageElement`: uses `naturalWidth`/`naturalHeight`, falling back to
//!   the `width`/`height` attributes. This engine does not load `<img>`
//!   pixel data into script, so the resulting bitmap has dimensions only.
//! - Any other object with positive numeric `width` and `height`, such as
//!   `ImageData` or a canvas, yields a dimensions-only bitmap.
//!
//! Options: `resizeWidth` and `resizeHeight` (the missing one keeps the
//! aspect ratio). `imageOrientation`, `premultiplyAlpha`, `colorSpaceConversion`
//! and `resizeQuality` are accepted and ignored.
//!
//! Limitations: this engine has no 2D canvas, so an `ImageBitmap` cannot yet
//! be drawn; its decoded RGBA pixels are retained internally for when it can.
//! Dimensions-only bitmaps carry no pixels. `ImageBitmap` is not transferable
//! or serializable, and `ImageBitmapRenderingContext` does not exist.

use std::sync::{Arc, Mutex};

use js::{JsResult, Object, Realm, Value};

use crate::interfaces;

/// Pixel storage behind an `ImageBitmap` wrapper.
struct BitmapData {
    /// Straight-alpha RGBA bytes, row-major, when pixels are known.
    rgba: Option<Vec<u8>>,
    width: u32,
    height: u32,
}

/// An error value with a DOMException-like `name`.
fn named_error(name: &str, message: &str) -> Value {
    let error = Object::with_prototype(Some(js::runtime::error_prototype("Error")));
    error.set("name", Value::String(name.into()));
    error.set("message", Value::String(message.into()));
    Value::Object(error)
}

fn reject(name: &str, message: &str) -> JsResult<Value> {
    Ok(js::runtime::rejected_promise(named_error(name, message)))
}

fn dimension(object: &Object, name: &str) -> f64 {
    match object.get(name) {
        Some(Value::Number(number)) => number,
        _ => 0.0,
    }
}

fn bitmap_object(data: BitmapData) -> Object {
    let object = Object::with_prototype(Some(interfaces::shared_prototype("ImageBitmap")));
    let data = Arc::new(Mutex::new(Some(data)));
    object.set_internal(Arc::clone(&data));
    for name in ["width", "height"] {
        let data = Arc::clone(&data);
        object.define_accessor(
            name,
            Arc::new(move || {
                let value = data.lock().unwrap().as_ref().map_or(0, |data| {
                    if name == "width" {
                        data.width
                    } else {
                        data.height
                    }
                });
                Ok(Value::Number(f64::from(value)))
            }),
            None,
        );
    }
    object.set_method(
        "close",
        Arc::new(move |_| {
            *data.lock().unwrap() = None;
            Ok(Value::Undefined)
        }),
    );
    object
}

/// Reads the data of an `ImageBitmap` wrapper: `None` if `object` is not one,
/// `Some(None)` if it was closed.
type BitmapSnapshot = (Option<Vec<u8>>, u32, u32);

fn bitmap_data(object: &Object) -> Option<Option<BitmapSnapshot>> {
    let state = object.internal::<Mutex<Option<BitmapData>>>()?;
    let locked = state.lock().unwrap();
    Some(
        locked
            .as_ref()
            .map(|data| (data.rgba.clone(), data.width, data.height)),
    )
}

/// Decodes the source into RGBA pixels or dimensions.
fn source_data(source: &Value) -> Result<BitmapData, (&'static str, &'static str)> {
    let (Value::Object(object) | Value::Array(object)) = source else {
        return Err((
            "TypeError",
            "The provided value is not of a supported image source type.",
        ));
    };
    if let Some(bytes) = crate::blob::bytes_of(object) {
        return match image::load_from_memory(&bytes) {
            Ok(decoded) => {
                let rgba = decoded.to_rgba8();
                Ok(BitmapData {
                    width: rgba.width(),
                    height: rgba.height(),
                    rgba: Some(rgba.into_raw()),
                })
            }
            Err(_) => Err((
                "InvalidStateError",
                "The source image could not be decoded.",
            )),
        };
    }
    if let Some(state) = bitmap_data(object) {
        return match state {
            Some((rgba, width, height)) => Ok(BitmapData {
                rgba,
                width,
                height,
            }),
            None => Err(("InvalidStateError", "The ImageBitmap has been closed.")),
        };
    }
    let (mut width, mut height) = (dimension(object, "width"), dimension(object, "height"));
    if matches!(object.get("naturalWidth"), Some(Value::Number(_))) {
        let natural = (
            dimension(object, "naturalWidth"),
            dimension(object, "naturalHeight"),
        );
        if natural.0 > 0.0 && natural.1 > 0.0 {
            (width, height) = natural;
        }
    }
    if width >= 1.0 && height >= 1.0 {
        return Ok(BitmapData {
            rgba: None,
            width: width as u32,
            height: height as u32,
        });
    }
    if object.get("width").is_some() {
        Err((
            "InvalidStateError",
            "The source image has no intrinsic dimensions.",
        ))
    } else {
        Err((
            "TypeError",
            "The provided value is not of a supported image source type.",
        ))
    }
}

fn crop_and_resize(
    data: BitmapData,
    crop: Option<[f64; 4]>,
    resize: (Option<f64>, Option<f64>),
) -> Result<BitmapData, (&'static str, &'static str)> {
    let mut data = data;
    if let Some([sx, sy, sw, sh]) = crop {
        if sw == 0.0 || sh == 0.0 || !sw.is_finite() || !sh.is_finite() {
            return Err(("RangeError", "The crop rectangle has zero width or height."));
        }
        let (x, w) = if sw < 0.0 { (sx + sw, -sw) } else { (sx, sw) };
        let (y, h) = if sh < 0.0 { (sy + sh, -sh) } else { (sy, sh) };
        let (x, y, w, h) = (x as i64, y as i64, w as u32, h as u32);
        let rgba = data.rgba.as_ref().map(|source| {
            let mut out = vec![0u8; w as usize * h as usize * 4];
            for row in 0..h as i64 {
                for column in 0..w as i64 {
                    let (sx, sy) = (x + column, y + row);
                    if sx < 0
                        || sy < 0
                        || sx >= i64::from(data.width)
                        || sy >= i64::from(data.height)
                    {
                        continue;
                    }
                    let from = (sy as usize * data.width as usize + sx as usize) * 4;
                    let to = (row as usize * w as usize + column as usize) * 4;
                    out[to..to + 4].copy_from_slice(&source[from..from + 4]);
                }
            }
            out
        });
        data = BitmapData {
            rgba,
            width: w.max(1),
            height: h.max(1),
        };
    }
    let (resize_width, resize_height) = resize;
    if resize_width.is_some() || resize_height.is_some() {
        let ratio = f64::from(data.width) / f64::from(data.height);
        let (width, height) = match (resize_width, resize_height) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w / ratio),
            (None, Some(h)) => (h * ratio, h),
            (None, None) => unreachable!(),
        };
        if !(width >= 1.0 && height >= 1.0 && width < 65536.0 && height < 65536.0) {
            return Err(("InvalidStateError", "The resize dimensions are invalid."));
        }
        let (width, height) = (width.round() as u32, height.round() as u32);
        let rgba = data.rgba.take().and_then(|raw| {
            image::RgbaImage::from_raw(data.width, data.height, raw).map(|buffer| {
                image::imageops::resize(
                    &buffer,
                    width,
                    height,
                    image::imageops::FilterType::Triangle,
                )
                .into_raw()
            })
        });
        data = BitmapData {
            rgba,
            width,
            height,
        };
    }
    Ok(data)
}

fn create_image_bitmap(arguments: &[Value]) -> JsResult<Value> {
    let Some(source) = arguments.first() else {
        return crate::fetch::rejected(
            "Failed to execute 'createImageBitmap' on 'Window': 1 argument required, but only 0 present.",
        );
    };
    let numbers: Vec<f64> = arguments[1..]
        .iter()
        .take(4)
        .map_while(|value| match value {
            Value::Number(number) => Some(*number),
            _ => None,
        })
        .collect();
    let crop = (numbers.len() == 4).then(|| [numbers[0], numbers[1], numbers[2], numbers[3]]);
    let options = arguments.iter().skip(1).find_map(|value| match value {
        Value::Object(options) => Some(options.clone()),
        _ => None,
    });
    let option = |name: &str| {
        options
            .as_ref()
            .and_then(|options| match options.get(name) {
                Some(Value::Number(number)) => Some(number),
                _ => None,
            })
    };
    let resize = (option("resizeWidth"), option("resizeHeight"));
    let result = source_data(source).and_then(|data| crop_and_resize(data, crop, resize));
    match result {
        Ok(data) => Ok(crate::fetch::fulfilled(Value::Object(bitmap_object(data)))),
        Err(("TypeError", message)) => crate::fetch::rejected(message),
        Err((name, message)) => reject(name, message),
    }
}

/// Registers `createImageBitmap` and the `ImageBitmap` interface.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    let (constructor, _) = interfaces::define("ImageBitmap", None, None);
    interfaces::attach(&constructor, &interfaces::shared_prototype("ImageBitmap"));
    interfaces::expose(realm, "ImageBitmap", Value::Function(constructor))?;
    let function: js::HostFunction = Arc::new(create_image_bitmap);
    realm.register_global_function("createImageBitmap", Arc::clone(&function))?;
    if let Some(Value::Object(window)) = realm.registered_global_value("window") {
        window.set_method("createImageBitmap", function);
        window.set_enumerable("createImageBitmap", false);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    /// A 2x1 PNG: one red pixel and one blue pixel.
    fn png_bytes() -> Vec<u8> {
        let mut buffer = image::RgbaImage::new(2, 1);
        buffer.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        buffer.put_pixel(1, 0, image::Rgba([0, 0, 255, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        buffer.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn run(script: &str) -> Value {
        let mut realm = Realm::new();
        let window = crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        let bytes: Vec<String> = png_bytes().iter().map(u8::to_string).collect();
        let source = format!(
            "var bytes = [{}]; var blob = new Blob([bytes], {{type: 'image/png'}});\
             var out = []; {script}",
            bytes.join(",")
        );
        realm.evaluate_script(&source).unwrap();
        crate::run_window_microtasks(&window).unwrap();
        realm.evaluate_script("out.join()").unwrap()
    }

    #[test]
    fn decodes_blob_and_closes() {
        assert_eq!(
            run("createImageBitmap(blob).then(function (b) {\
                   out.push(b instanceof ImageBitmap, b.width, b.height); b.close(); out.push(b.width);\
                 });"),
            Value::String("true,2,1,0".into())
        );
    }

    #[test]
    fn crops_resizes_and_rejects_bad_input() {
        assert_eq!(
            run(
                "createImageBitmap(blob, 0, 0, 1, 1).then(function (b) { out.push(b.width + 'x' + b.height); });\
                 createImageBitmap(blob, {resizeWidth: 4}).then(function (b) { out.push(b.width + 'x' + b.height); });\
                 createImageBitmap(new Blob(['nope'])).catch(function (e) { out.push(e.name); });\
                 createImageBitmap({width: 3, height: 5}).then(function (b) { out.push(b.width + 'x' + b.height); });\
                 createImageBitmap(42).catch(function (e) { out.push(e.name); });"
            ),
            Value::String("1x1,4x2,InvalidStateError,3x5,TypeError".into())
        );
    }
}
