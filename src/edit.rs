//! Scene operations on a version 10 document: addressing, JSON properties,
//! structural edits and safe saving.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json, json};

use crate::scene::{euler_deg_to_quat, quat_to_euler_deg};
use crate::v10::{self, Doc, Instance, UDim, Value, set};
use crate::{api, store};

type Result<T> = std::result::Result<T, String>;

const SERVICES: &[&str] = &[
    "Workspace",
    "Lighting",
    "Players",
    "ReplicatedStorage",
    "ServerScriptService",
    "ServerStorage",
    "SoundService",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
    "StarterPlayerScripts",
    "StarterCharacterScripts",
];

pub fn is_script(class: &str) -> bool {
    matches!(class, "Script" | "LocalScript" | "ModuleScript")
}

pub fn load(file: &str) -> Result<(PathBuf, Doc)> {
    let path = store::normalize(file)?;
    let bytes = fs::read(&path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    let doc = v10::decode(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((path, doc))
}

/// Backs up, checks the new bytes read back identically, then renames into place.
pub fn save(path: &Path, doc: &Doc) -> Result<Option<PathBuf>> {
    let bytes = v10::encode(doc)?;
    if v10::decode(&bytes)?.instances != doc.instances {
        return Err("refusing to save, the encoded project doesn't read back identically".into());
    }
    let backup = path.exists().then(|| store::backup(path)).transpose()?;
    let tmp = path.with_extension(format!("vrtx.tmp-{}", std::process::id()));
    fs::write(&tmp, &bytes).map_err(|e| format!("can't write {}: {e}", tmp.display()))?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("can't replace {}: {e}", path.display()));
    }
    Ok(backup)
}

pub fn path_of(doc: &Doc, mut i: usize) -> String {
    let mut parts = vec![doc.instances[i].name().to_string()];
    while let Some(p) = doc.instances[i].parent {
        i = p;
        parts.push(doc.instances[i].name().to_string());
    }
    parts.reverse();
    parts.join("/")
}

pub fn resolve(doc: &Doc, spec: &str) -> Result<usize> {
    if let Some(n) = spec.strip_prefix('#') {
        let i: usize = n.parse().map_err(|_| format!("bad index {spec:?}"))?;
        return (i < doc.instances.len())
            .then_some(i)
            .ok_or(format!("no instance {spec}"));
    }
    let hits: Vec<usize> = (0..doc.instances.len())
        .filter(|&i| path_of(doc, i) == spec)
        .collect();
    match hits[..] {
        [one] => Ok(one),
        [] => Err(format!("no instance at {spec:?}, see list_instances")),
        _ => Err(format!(
            "{spec:?} is ambiguous, use one of {}",
            hits.iter()
                .map(|i| format!("#{i}"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Like `resolve`, but creates a service the file doesn't store yet.
pub fn resolve_or_service(doc: &mut Doc, spec: &str) -> Result<usize> {
    match resolve(doc, spec) {
        Err(_) if SERVICES.contains(&spec) => {
            doc.instances.push(Instance::new(spec, None));
            Ok(doc.instances.len() - 1)
        }
        other => other,
    }
}

/// `root` and everything below it, parents first.
pub fn subtree(doc: &Doc, root: usize) -> Vec<usize> {
    let mut out = vec![root];
    let mut at = 0;
    while at < out.len() {
        let parent = out[at];
        out.extend((0..doc.instances.len()).filter(|&i| doc.instances[i].parent == Some(parent)));
        at += 1;
    }
    out
}

/// Rebuilds the list from `order` (old indices), remapping parents.
fn reindex(doc: &mut Doc, order: &[usize]) {
    let new: BTreeMap<usize, usize> = order.iter().enumerate().map(|(n, &o)| (o, n)).collect();
    doc.instances = order
        .iter()
        .map(|&o| {
            let mut inst = doc.instances[o].clone();
            inst.parent = inst.parent.map(|p| new[&p]);
            inst
        })
        .collect();
}

pub fn delete(doc: &mut Doc, targets: &[usize]) -> Result<usize> {
    let mut gone = std::collections::BTreeSet::new();
    for &t in targets {
        if doc.instances[t].parent.is_none() {
            return Err(format!(
                "{} is a service, it can't be deleted",
                doc.instances[t].name()
            ));
        }
        gone.extend(subtree(doc, t));
    }
    let keep: Vec<usize> = (0..doc.instances.len())
        .filter(|i| !gone.contains(i))
        .collect();
    reindex(doc, &keep);
    Ok(gone.len())
}

pub fn move_to(doc: &mut Doc, i: usize, parent: usize) -> Result<usize> {
    if doc.instances[i].parent.is_none() {
        return Err("services can't be moved".into());
    }
    let tree = subtree(doc, i);
    if tree.contains(&parent) {
        return Err("can't move an instance inside itself".into());
    }
    doc.instances[i].parent = Some(parent);
    // the moved block goes to the end so it follows its new parent
    let mut order: Vec<usize> = (0..doc.instances.len())
        .filter(|n| !tree.contains(n))
        .collect();
    order.extend(&tree);
    reindex(doc, &order);
    Ok(doc.instances.len() - tree.len())
}

/// Adds `count` copies. Each is shifted a further `offset` studs, which makes
/// rows, stairs and walls.
pub fn duplicate(
    doc: &mut Doc,
    i: usize,
    parent: Option<usize>,
    name: Option<&str>,
    count: usize,
    offset: [f32; 3],
) -> Result<Vec<usize>> {
    if doc.instances[i].parent.is_none() {
        return Err("services can't be duplicated".into());
    }
    let tree = subtree(doc, i);
    if parent.is_some_and(|p| tree.contains(&p)) {
        return Err("can't copy an instance inside itself".into());
    }
    if tree.len().saturating_mul(count) > 20_000 {
        return Err("that would add more than 20000 instances".into());
    }
    let mut roots = Vec::new();
    for n in 1..=count {
        let mut new = BTreeMap::new();
        for &old in &tree {
            let mut copy = doc.instances[old].clone();
            if old == i {
                copy.parent = parent.or(copy.parent);
                if let Some(base) = name {
                    let label = if count == 1 {
                        base.into()
                    } else {
                        format!("{base}{n}")
                    };
                    set_name(&mut copy, &label);
                }
                roots.push(doc.instances.len());
            } else {
                copy.parent = copy.parent.map(|p| new[&p]);
            }
            if let Some(Value::CFrame { pos, rot }) = copy.prop("CFrame").cloned() {
                let pos = std::array::from_fn(|a| pos[a] + offset[a] * n as f32);
                set(&mut copy.props, "CFrame", Some(Value::CFrame { pos, rot }));
            }
            new.insert(old, doc.instances.len());
            doc.instances.push(copy);
        }
    }
    Ok(roots)
}

fn text(s: &str) -> Value {
    Value::Str {
        text: s.into(),
        shared: false,
    }
}

pub fn set_name(inst: &mut Instance, name: &str) {
    set(&mut inst.props, "Name", Some(text(name)));
}

fn triple(v: &Json) -> Result<[f32; 3]> {
    let a: Option<Vec<f64>> = v
        .as_array()
        .filter(|a| a.len() == 3)
        .and_then(|a| a.iter().map(Json::as_f64).collect());
    let a = a.ok_or_else(|| format!("expected [x, y, z], got {v}"))?;
    Ok([a[0] as f32, a[1] as f32, a[2] as f32])
}

fn color(v: &Json) -> Result<[f32; 3]> {
    if let Some(s) = v.as_str() {
        let h = s.trim_start_matches('#');
        if h.len() == 6
            && h.is_ascii()
            && let Ok(n) = u32::from_str_radix(h, 16)
        {
            return Ok([16, 8, 0].map(|s| ((n >> s) & 255) as f32 / 255.0));
        }
        return Err(format!("expected a color like \"#FFAA00\", got {s:?}"));
    }
    triple(v)
}

fn enum_value(kind: &str, item: &str) -> Result<Value> {
    if let Some((_, items)) = api::get().find_enum(kind)
        && !items.iter().any(|i| i == item)
    {
        return Err(format!(
            "Enum.{kind} has no {item:?}, it has {}",
            items.join(", ")
        ));
    }
    Ok(Value::Enum {
        kind: kind.into(),
        item: item.into(),
    })
}

fn enum_of(property: &str) -> Option<&'static str> {
    Some(match property {
        "Material" => "Material",
        "Shape" => "PartType",
        "Face" => "NormalId",
        "TextXAlignment" => "TextXAlignment",
        "TextYAlignment" => "TextYAlignment",
        "AutomaticSize" => "AutomaticSize",
        "Font" => "Font",
        p if p.ends_with("Surface") => "SurfaceType",
        _ => return None,
    })
}

fn number(n: f64) -> Value {
    // Studio stores whole numbers as integers
    if n.fract() == 0.0 && n.abs() < 1e15 {
        Value::Int(n as i64)
    } else {
        Value::Num(n)
    }
}

fn numbers<const N: usize>(v: &Json) -> Result<[f32; N]> {
    let a: Option<Vec<f64>> = v
        .as_array()
        .filter(|a| a.len() == N)
        .and_then(|a| a.iter().map(Json::as_f64).collect());
    let a = a.ok_or_else(|| format!("expected {N} numbers, got {v}"))?;
    Ok(std::array::from_fn(|i| a[i] as f32))
}

fn udim(scale: f32, offset: f32) -> UDim {
    UDim {
        scale,
        offset: offset.round() as i64,
    }
}

fn udim2(v: &Json) -> Result<Value> {
    let [sx, ox, sy, oy] = numbers(v)?;
    Ok(Value::UDim2([udim(sx, ox), udim(sy, oy)]))
}

/// Classes whose Position and Size are screen coordinates, not studs.
pub fn is_gui_object(class: &str) -> bool {
    matches!(
        class,
        "Frame"
            | "TextLabel"
            | "TextButton"
            | "TextBox"
            | "ImageLabel"
            | "ImageButton"
            | "ScrollingFrame"
            | "CanvasGroup"
            | "BillboardGui"
    )
}

/// The value types that only exist on interface instances.
fn gui_value(class: &str, name: &str, v: &Json) -> Option<Result<Value>> {
    if !v.is_array() {
        return None;
    }
    Some(match name {
        "Position" | "Size" if is_gui_object(class) => udim2(v),
        "CanvasSize" | "CellSize" | "CellPadding" => udim2(v),
        "AnchorPoint" => numbers(v).map(Value::Vector2),
        "CornerRadius" | "Padding" | "PaddingTop" | "PaddingBottom" | "PaddingLeft"
        | "PaddingRight" => numbers(v).map(|[s, o]| Value::UDim(udim(s, o))),
        _ => return None,
    })
}

/// Uploaded assets are stored as paths: `Image = 8511` is `/texture/8511`.
fn asset_path(name: &str, v: &Json) -> Option<String> {
    let folder = match name {
        "Image" | "HoverImage" | "PressedImage" | "Texture" => "texture",
        "MeshId" => "mesh",
        _ => return None,
    };
    let id = match v {
        Json::Number(n) => n.as_u64()?,
        Json::String(s) => s.parse().ok()?,
        _ => return None,
    };
    Some(format!("/{folder}/{id}"))
}

fn convert(name: &str, v: &Json, old: Option<&Value>) -> Result<Value> {
    if let Some(path) = asset_path(name, v) {
        return Ok(text(&path));
    }
    if let Some(obj) = v.as_object() {
        if let Some(x) = obj.get("udim2") {
            return udim2(x);
        }
        if let Some(x) = obj.get("udim") {
            return numbers(x).map(|[s, o]| Value::UDim(udim(s, o)));
        }
        if let Some(x) = obj.get("vector2") {
            return numbers(x).map(Value::Vector2);
        }
        if let Some(x) = obj.get("vector3") {
            return Ok(Value::Vector3(triple(x)?));
        }
        if let Some(x) = obj.get("color") {
            return Ok(Value::Color(color(x)?));
        }
        if let Some((kind, item)) = obj
            .get("enum")
            .and_then(Json::as_str)
            .and_then(|s| s.split_once('.'))
        {
            return enum_value(kind, item);
        }
        return Err(format!(
            "{name}: use {{\"vector3\": ..}}, {{\"vector2\": ..}}, {{\"udim\": ..}}, {{\"udim2\": ..}}, {{\"color\": ..}} or {{\"enum\": \"Type.Item\"}}"
        ));
    }
    let is_color =
        matches!(old, Some(Value::Color(_))) || name.ends_with("Color") || name.ends_with("Color3");
    Ok(match v {
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => number(n.as_f64().ok_or("number out of range")?),
        Json::String(s) if is_color || name == "Ambient" => {
            Value::Color(color(v).map_err(|e| format!("{s}: {e}"))?)
        }
        Json::String(s) => match enum_of(name) {
            Some(kind) => enum_value(kind, s)?,
            None => text(s),
        },
        Json::Array(_) if is_color || name == "Ambient" => Value::Color(color(v)?),
        Json::Array(_) => Value::Vector3(triple(v)?),
        _ => return Err(format!("{name}: unsupported value {v}")),
    })
}

/// Applies `{"Size": [..], "Color": "#..", "Material": "Wood", ...}`. `Position`
/// and `Rotation` (degrees) edit the CFrame, null removes a property.
pub fn apply_props(inst: &mut Instance, props: &Map<String, Json>) -> Result<()> {
    for (name, v) in props {
        if let Some(value) = gui_value(&inst.class, name, v) {
            set(&mut inst.props, name, Some(value?));
            continue;
        }
        match name.as_str() {
            // on an interface object these are plain properties, not the CFrame
            "Position" | "Rotation" if !is_gui_object(&inst.class) => {
                let (mut pos, mut rot) = match inst.prop("CFrame") {
                    Some(Value::CFrame { pos, rot }) => (*pos, *rot),
                    _ => ([0.0; 3], None),
                };
                if name == "Position" {
                    pos = triple(v)?;
                } else {
                    let deg = triple(v)?;
                    rot = (deg != [0.0; 3]).then(|| euler_deg_to_quat(deg));
                }
                set(&mut inst.props, "CFrame", Some(Value::CFrame { pos, rot }));
            }
            "Parent" | "ClassName" => {
                return Err(format!(
                    "{name} can't be set, use move_instance or create_instances"
                ));
            }
            _ => {
                let value = if v.is_null() {
                    None
                } else {
                    Some(convert(name, v, inst.prop(name))?)
                };
                set(&mut inst.props, name, value);
            }
        }
    }
    Ok(())
}

pub fn apply_attrs(inst: &mut Instance, attrs: &Map<String, Json>) -> Result<()> {
    for (name, v) in attrs {
        let value = if v.is_null() {
            None
        } else if v.is_array() {
            Some(Value::Vector3(triple(v)?))
        } else if let Some(s) = v.as_str() {
            Some(text(s))
        } else {
            Some(convert("attribute", v, None)?)
        };
        set(&mut inst.attrs, name, value);
    }
    Ok(())
}

pub fn value_json(v: &Value) -> Json {
    match v {
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Num(n) => json!(n),
        Value::Str { text, .. } => json!(text),
        Value::Vector3(v) => json!(v),
        Value::Vector2(v) => json!({ "vector2": v }),
        Value::UDim(d) => json!({ "udim": [d.scale as f64, d.offset as f64] }),
        Value::UDim2([x, y]) => {
            json!({ "udim2": [x.scale as f64, x.offset as f64, y.scale as f64, y.offset as f64] })
        }
        Value::CFrame { pos, rot } => {
            json!({ "position": pos, "rotation": rot.map_or([0.0; 3], quat_to_euler_deg) })
        }
        Value::Color(c) => {
            let [r, g, b] = c.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
            json!(format!("#{r:02X}{g:02X}{b:02X}"))
        }
        Value::Enum { kind, item } => json!(format!("Enum.{kind}.{item}")),
    }
}

pub fn view(doc: &Doc, i: usize, with_source: bool) -> Json {
    let inst = &doc.instances[i];
    let props: Map<String, Json> = inst
        .props
        .iter()
        .map(|(n, v)| match v {
            Value::Str { text, .. } if n == "Source" && !with_source => (
                n.clone(),
                json!(format!("<{} lines>", text.lines().count())),
            ),
            _ => (n.clone(), value_json(v)),
        })
        .collect();
    let attrs: Map<String, Json> = inst
        .attrs
        .iter()
        .map(|(n, v)| (n.clone(), value_json(v)))
        .collect();
    json!({ "index": i, "path": path_of(doc, i), "class": inst.class, "properties": props, "attributes": attrs })
}

/// Differences between two documents, matching instances by path.
pub fn diff(old: &Doc, new: &Doc) -> Json {
    let keyed = |d: &Doc| {
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        let mut out = BTreeMap::new();
        for i in 0..d.instances.len() {
            let path = path_of(d, i);
            let n = seen.entry(path.clone()).or_insert(0);
            *n += 1;
            let key = if *n == 1 {
                path
            } else {
                format!("{path} ({n})")
            };
            out.insert(key, i);
        }
        out
    };
    let (a, b) = (keyed(old), keyed(new));
    let added: Vec<&String> = b.keys().filter(|k| !a.contains_key(*k)).collect();
    let removed: Vec<&String> = a.keys().filter(|k| !b.contains_key(*k)).collect();
    let mut changed = Map::new();
    for (key, &i) in &a {
        let Some(&j) = b.get(key) else { continue };
        let (x, y) = (view(old, i, true), view(new, j, true));
        if x["class"] != y["class"]
            || x["properties"] != y["properties"]
            || x["attributes"] != y["attributes"]
        {
            changed.insert(
                key.clone(),
                json!({ "before": x["properties"], "after": y["properties"],
                "attributes_before": x["attributes"], "attributes_after": y["attributes"] }),
            );
        }
    }
    json!({ "added": added, "removed": removed, "changed": changed })
}

/// What Studio's empty template holds.
pub fn template(project_id: &str) -> Doc {
    let mut workspace = Instance::new("Workspace", None);
    set(&mut workspace.props, "ProjectId", Some(text(project_id)));
    let mut base = Instance::new("Part", Some(0));
    let surface = |item: &str| Value::Enum {
        kind: "SurfaceType".into(),
        item: item.into(),
    };
    base.props = vec![
        ("Name".into(), text("Baseplate")),
        (
            "CFrame".into(),
            Value::CFrame {
                pos: [0.0, -2.0, 0.0],
                rot: None,
            },
        ),
        ("TopSurface".into(), surface("Studs")),
        ("BottomSurface".into(), surface("Inlet")),
        ("Size".into(), Value::Vector3([255.0, 4.0, 255.0])),
        ("Color".into(), Value::Color([100.0 / 255.0; 3])),
        ("Locked".into(), Value::Bool(true)),
    ];
    let services = [
        "Lighting",
        "ReplicatedStorage",
        "ServerScriptService",
        "StarterPlayerScripts",
    ];
    let mut instances = vec![workspace, base];
    instances.extend(services.map(|s| Instance::new(s, None)));
    Doc {
        strings: Vec::new(),
        instances,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(v: Json) -> Map<String, Json> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn edits_keep_parents_before_children() {
        let mut d = template("0123456789abcdef0123456789abcdef");
        let ws = resolve(&d, "Workspace").unwrap();
        let mut model = Instance::new("Model", Some(ws));
        set_name(&mut model, "Stairs");
        d.instances.push(model);
        let m = d.instances.len() - 1;
        let mut step = Instance::new("Part", Some(m));
        set_name(&mut step, "Step");
        apply_props(
            &mut step,
            &props(json!({"Position": [0, 1, 0], "Color": "#FF0000", "Material": "Wood"})),
        )
        .unwrap();
        d.instances.push(step);

        duplicate(&mut d, m, None, Some("Copy"), 3, [0.0, 2.0, 0.0]).unwrap();
        let third = resolve(&d, "Workspace/Copy3/Step").unwrap();
        assert_eq!(
            view(&d, third, false)["properties"]["CFrame"]["position"],
            json!([0.0, 7.0, 0.0])
        );

        let rs = resolve(&d, "ReplicatedStorage").unwrap();
        let from = resolve(&d, "Workspace/Stairs").unwrap();
        move_to(&mut d, from, rs).unwrap();
        resolve(&d, "ReplicatedStorage/Stairs/Step").unwrap();
        let gone = resolve(&d, "Workspace/Copy1").unwrap();
        assert_eq!(delete(&mut d, &[gone]).unwrap(), 2);
        let back = v10::decode(&v10::encode(&d).unwrap()).unwrap();
        assert_eq!(back.instances, d.instances);
    }

    #[test]
    fn asset_ids_become_paths() {
        assert_eq!(asset_path("Image", &json!(8511)).as_deref(), Some("/texture/8511"));
        assert_eq!(asset_path("MeshId", &json!("12")).as_deref(), Some("/mesh/12"));
        assert_eq!(asset_path("Image", &json!("/texture/8511")), None);
        assert_eq!(asset_path("Size", &json!(1)), None);
    }

    #[test]
    fn interface_values() {
        let mut f = Instance::new("Frame", None);
        apply_props(
            &mut f,
            &props(json!({"Position": [0.5, -22, 0, 7], "Size": [1, 0, 0, 40], "AnchorPoint": [0.5, 1], "Rotation": 15})),
        )
        .unwrap();
        assert!(matches!(f.prop("Position"), Some(Value::UDim2([x, _])) if x.offset == -22));
        assert!(matches!(f.prop("Rotation"), Some(Value::Int(15))));
        assert!(f.prop("CFrame").is_none());
        let mut c = Instance::new("UICorner", None);
        apply_props(&mut c, &props(json!({"CornerRadius": [0, 8]}))).unwrap();
        let d = Doc {
            strings: Vec::new(),
            instances: vec![f, c],
        };
        let back = v10::decode(&v10::encode(&d).unwrap()).unwrap();
        assert_eq!(back.instances, d.instances);
    }

    #[test]
    fn bad_values_are_refused() {
        let mut p = Instance::new("Part", None);
        assert!(apply_props(&mut p, &props(json!({"Material": "Neon"}))).is_err());
        assert!(apply_props(&mut p, &props(json!({"Color": "red"}))).is_err());
        assert!(apply_props(&mut p, &props(json!({"Size": [1, 2]}))).is_err());
        assert!(resolve(&template("x"), "Workspace/Nope").is_err());
    }
}
