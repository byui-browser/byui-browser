//! The Geometry Interfaces: `DOMRectReadOnly`, `DOMRect`, `DOMPointReadOnly`,
//! `DOMPoint`, and `DOMRectList`.
//!
//! Instances keep their numbers in shared host state and expose `x`, `y`,
//! `width`, `height`, `top`, `right`, `bottom`, and `left` as accessors, so
//! the derived edges follow later changes to a mutable `DOMRect`. `top` and
//! `left` use the smaller of the two edges, so negative sizes behave as the
//! specification requires. `toJSON()` returns a plain object snapshot.
//!
//! Limitations: `DOMMatrix`, `DOMQuad`, `DOMRect.fromQuad`, and
//! `DOMPoint.matrixTransform` are not implemented; `DOMRectList` is an
//! array-like object (indexed properties plus `length` and `item()`) whose
//! contents are fixed when it is created. The `*ReadOnly` interfaces are
//! enforced only by omitting setters, so assignment is silently ignored.

use std::sync::{Arc, Mutex};

use js::{JsResult, Object, Realm, Value};

use crate::interfaces;

fn number(value: Option<&Value>, default: f64) -> f64 {
    match value {
        None | Some(Value::Undefined) => default,
        Some(Value::Number(number)) => *number,
        Some(other) => other.to_string().trim().parse().unwrap_or(f64::NAN),
    }
}

type Cells = Arc<Mutex<[f64; 4]>>;

fn define_cell(object: &Object, name: &str, cells: &Cells, index: usize, writable: bool) {
    let getter = Arc::clone(cells);
    let setter = writable.then(|| {
        let cells = Arc::clone(cells);
        Arc::new(move |value: Value| {
            cells.lock().unwrap()[index] = number(Some(&value), f64::NAN);
            Ok(())
        }) as js::runtime::HostSetter
    });
    object.define_accessor(
        name,
        Arc::new(move || Ok(Value::Number(getter.lock().unwrap()[index]))),
        setter,
    );
}

fn define_derived(
    object: &Object,
    name: &str,
    cells: &Cells,
    compute: impl Fn(&[f64; 4]) -> f64 + Send + Sync + 'static,
) {
    let cells = Arc::clone(cells);
    object.define_accessor(
        name,
        Arc::new(move || Ok(Value::Number(compute(&cells.lock().unwrap())))),
        None,
    );
}

/// Builds a rectangle with the prototype `interface` (`DOMRect` or
/// `DOMRectReadOnly`).
fn rect_object(interface: &'static str, x: f64, y: f64, width: f64, height: f64) -> Object {
    let object = Object::with_prototype(Some(interfaces::shared_prototype(interface)));
    let cells: Cells = Arc::new(Mutex::new([x, y, width, height]));
    let writable = interface == "DOMRect";
    for (index, name) in ["x", "y", "width", "height"].into_iter().enumerate() {
        define_cell(&object, name, &cells, index, writable);
    }
    define_derived(&object, "left", &cells, |c| c[0].min(c[0] + c[2]));
    define_derived(&object, "right", &cells, |c| c[0].max(c[0] + c[2]));
    define_derived(&object, "top", &cells, |c| c[1].min(c[1] + c[3]));
    define_derived(&object, "bottom", &cells, |c| c[1].max(c[1] + c[3]));
    let json = Arc::clone(&cells);
    object.set_method(
        "toJSON",
        Arc::new(move |_| {
            let c = *json.lock().unwrap();
            let out = Object::new();
            for (name, value) in [
                ("x", c[0]),
                ("y", c[1]),
                ("width", c[2]),
                ("height", c[3]),
                ("top", c[1].min(c[1] + c[3])),
                ("right", c[0].max(c[0] + c[2])),
                ("bottom", c[1].max(c[1] + c[3])),
                ("left", c[0].min(c[0] + c[2])),
            ] {
                out.set(name, Value::Number(value));
            }
            Ok(Value::Object(out))
        }),
    );
    object
}

/// A new `DOMRect` at (`x`, `y`) in CSS pixels with the given size.
pub(crate) fn dom_rect(x: f64, y: f64, width: f64, height: f64) -> Object {
    rect_object("DOMRect", x, y, width, height)
}

/// A new `DOMRectReadOnly` at (`x`, `y`) in CSS pixels with the given size.
pub(crate) fn dom_rect_read_only(x: f64, y: f64, width: f64, height: f64) -> Object {
    rect_object("DOMRectReadOnly", x, y, width, height)
}

/// A new `DOMRectList` holding `rects`, as returned by `getClientRects()`.
pub(crate) fn dom_rect_list(rects: Vec<Object>) -> Object {
    let list = Object::with_prototype(Some(interfaces::shared_prototype("DOMRectList")));
    let count = rects.len();
    for (index, rect) in rects.into_iter().enumerate() {
        list.set(index.to_string(), Value::Object(rect));
    }
    list.set("length", Value::Number(count as f64));
    let items = list.clone();
    list.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = arguments
                .first()
                .and_then(|value| value.to_string().parse::<usize>().ok());
            Ok(index
                .and_then(|index| items.get(&index.to_string()))
                .unwrap_or(Value::Null))
        }),
    );
    list
}

fn point_object(interface: &'static str, c: [f64; 4]) -> Object {
    let object = Object::with_prototype(Some(interfaces::shared_prototype(interface)));
    let cells: Cells = Arc::new(Mutex::new(c));
    let writable = interface == "DOMPoint";
    for (index, name) in ["x", "y", "z", "w"].into_iter().enumerate() {
        define_cell(&object, name, &cells, index, writable);
    }
    let json = Arc::clone(&cells);
    object.set_method(
        "toJSON",
        Arc::new(move |_| {
            let c = *json.lock().unwrap();
            let out = Object::new();
            for (name, value) in ["x", "y", "z", "w"].into_iter().zip(c) {
                out.set(name, Value::Number(value));
            }
            Ok(Value::Object(out))
        }),
    );
    object
}

fn register_rect(
    realm: &mut Realm,
    name: &'static str,
    parent: Option<&'static str>,
) -> JsResult<()> {
    let make = move |arguments: &[Value]| {
        Ok(Value::Object(rect_object(
            name,
            number(arguments.first(), 0.0),
            number(arguments.get(1), 0.0),
            number(arguments.get(2), 0.0),
            number(arguments.get(3), 0.0),
        )))
    };
    let (constructor, _) = interfaces::define(name, None, Some(Arc::new(make)));
    let shared = interfaces::shared_prototype(name);
    if let Some(parent) = parent {
        shared.set_prototype(Some(interfaces::shared_prototype(parent)));
    }
    interfaces::attach(&constructor, &shared);
    let from_rect = move |arguments: &[Value]| {
        let (mut x, mut y, mut w, mut h) = (0.0, 0.0, 0.0, 0.0);
        if let Some(Value::Object(init)) = arguments.first() {
            x = number(init.get("x").as_ref(), 0.0);
            y = number(init.get("y").as_ref(), 0.0);
            w = number(init.get("width").as_ref(), 0.0);
            h = number(init.get("height").as_ref(), 0.0);
        }
        Ok(Value::Object(rect_object(name, x, y, w, h)))
    };
    constructor.set_own_property(
        "fromRect",
        Value::Function(js::Function::from_host("fromRect", Arc::new(from_rect))),
    );
    interfaces::expose(realm, name, Value::Function(constructor))
}

fn register_point(
    realm: &mut Realm,
    name: &'static str,
    parent: Option<&'static str>,
) -> JsResult<()> {
    let make = move |arguments: &[Value]| {
        Ok(Value::Object(point_object(
            name,
            [
                number(arguments.first(), 0.0),
                number(arguments.get(1), 0.0),
                number(arguments.get(2), 0.0),
                number(arguments.get(3), 1.0),
            ],
        )))
    };
    let (constructor, _) = interfaces::define(name, None, Some(Arc::new(make)));
    let shared = interfaces::shared_prototype(name);
    if let Some(parent) = parent {
        shared.set_prototype(Some(interfaces::shared_prototype(parent)));
    }
    interfaces::attach(&constructor, &shared);
    let from_point = move |arguments: &[Value]| {
        let mut c = [0.0, 0.0, 0.0, 1.0];
        if let Some(Value::Object(init)) = arguments.first() {
            for (slot, key) in c.iter_mut().zip(["x", "y", "z", "w"]) {
                *slot = number(init.get(key).as_ref(), *slot);
            }
        }
        Ok(Value::Object(point_object(name, c)))
    };
    constructor.set_own_property(
        "fromPoint",
        Value::Function(js::Function::from_host("fromPoint", Arc::new(from_point))),
    );
    interfaces::expose(realm, name, Value::Function(constructor))
}

/// Registers the geometry interfaces as globals and `window` properties.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    register_rect(realm, "DOMRectReadOnly", None)?;
    register_rect(realm, "DOMRect", Some("DOMRectReadOnly"))?;
    register_point(realm, "DOMPointReadOnly", None)?;
    register_point(realm, "DOMPoint", Some("DOMPointReadOnly"))?;
    let (list, _) = interfaces::define("DOMRectList", None, None);
    interfaces::attach(&list, &interfaces::shared_prototype("DOMRectList"));
    interfaces::expose(realm, "DOMRectList", Value::Function(list))
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> Realm {
        let mut realm = Realm::new();
        crate::register_window(&mut realm).unwrap();
        realm
    }

    #[test]
    fn dom_rect_derives_edges_and_serializes() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var r = new DOMRect(10, 20, -4, 6); var f = DOMRect.fromRect({width: 3, height: 2});\
                 var j = JSON.stringify(new DOMRectReadOnly(1, 2, 3, 4));\
                 r.width = 5;\
                 [r instanceof DOMRect, r instanceof DOMRectReadOnly, r.left, r.right, r.top, r.bottom,\
                  f.width, f.x, j].join()"
            ),
            Ok(Value::String(
                "true,true,10,15,20,26,3,0,{\"x\":1,\"y\":2,\"width\":3,\"height\":4,\"top\":2,\"right\":4,\"bottom\":6,\"left\":1}"
                    .into()
            ))
        );
    }

    #[test]
    fn dom_point_defaults_w_to_one() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var p = new DOMPoint(1, 2); var q = DOMPointReadOnly.fromPoint({x: 5});\
                 [p instanceof DOMPointReadOnly, p.x, p.y, p.z, p.w, q.x, q.w].join()"
            ),
            Ok(Value::String("true,1,2,0,1,5,1".into()))
        );
    }
}
