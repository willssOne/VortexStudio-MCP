//! The MCP surface, for format version 10. Every tool loads the project fresh
//! from disk, and a batch is saved only if all of it succeeds.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::{self, JsonSchema};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api;
use crate::edit::{self, is_script, path_of, resolve};
use crate::lint::{self, ScriptKind, Severity};
use crate::live::{self, Kind};
use crate::store;
use crate::v10::{Doc, Instance, Value as Prop, set};
use crate::web;

type ToolResult = Result<String, String>;

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"))
}

fn save(path: &Path, doc: &Doc, mut summary: Value) -> ToolResult {
    let backup = edit::save(path, doc)?;
    summary["saved"] = json!(path.display().to_string());
    if let Some(b) = backup {
        summary["backup"] = json!(b.display().to_string());
    }
    if store::studio_running() {
        summary["warning"] = json!(
            "Vortex Studio is running. Reopen the file to see the changes and don't save from an old window, it would overwrite them."
        );
    }
    Ok(pretty(&summary))
}

fn kind_of(class: &str) -> Option<ScriptKind> {
    match class {
        "Script" => Some(ScriptKind::Script),
        "LocalScript" => Some(ScriptKind::LocalScript),
        "ModuleScript" => Some(ScriptKind::ModuleScript),
        _ => None,
    }
}

/// Lints and stores a script's source, refusing syntax errors unless allowed.
fn put_source(
    inst: &mut Instance,
    source: &str,
    allow_errors: bool,
) -> Result<Vec<lint::Diagnostic>, String> {
    let kind = kind_of(&inst.class)
        .ok_or_else(|| format!("{} is a {}, not a script", inst.name(), inst.class))?;
    let found = lint::lint(source, kind);
    if let Some(d) = found.iter().find(|d| d.rule == "syntax")
        && !allow_errors
    {
        return Err(format!(
            "nothing saved, {} has a syntax error on line {}: {}",
            inst.name(),
            d.line,
            d.message
        ));
    }
    set(
        &mut inst.props,
        "Source",
        Some(Prop::Str {
            text: source.into(),
            shared: false,
        }),
    );
    Ok(found)
}

fn scripts(doc: &Doc) -> impl Iterator<Item = (usize, &str)> {
    (0..doc.instances.len())
        .filter(|&i| is_script(&doc.instances[i].class))
        .map(|i| (i, doc.instances[i].text("Source").unwrap_or("")))
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileArg {
    /// Path to the .vrtx project. ~ and Wine style Z:\\ paths work.
    pub file: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListArgs {
    pub file: String,
    /// Only this instance and what is below it.
    pub root: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetArgs {
    pub file: String,
    /// Path like "Workspace/Model/Part" or index like "#12".
    pub instance: String,
    pub include_source: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FindArgs {
    pub file: String,
    pub class: Option<String>,
    /// Case insensitive.
    pub name_contains: Option<String>,
    pub under: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchArgs {
    pub file: String,
    pub pattern: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NewProjectArgs {
    pub file: String,
    /// Replace an existing file (backed up first).
    pub overwrite: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NewInstance {
    /// Path or "#index". May be an instance created earlier in the same call.
    pub parent: String,
    /// Any class: Part, Model, Folder, Script, PointLight, SpawnLocation, ...
    pub class: String,
    pub name: String,
    /// e.g. {"Position": [0,1,0], "Rotation": [0,45,0], "Size": [4,1,4], "Color": "#FF8800",
    /// "Material": "Wood", "Shape": "Ball", "Anchored": true, "Transparency": 0.5}.
    /// Interface objects (under a ScreenGui in StarterGui): Position and Size are
    /// [xScale, xOffset, yScale, yOffset], AnchorPoint [x, y], CornerRadius [scale, offset],
    /// BackgroundColor3, TextColor3, Text, TextSize, TextXAlignment "Left", Visible, ZIndex.
    pub properties: Option<Map<String, Value>>,
    pub attributes: Option<Map<String, Value>>,
    /// Script classes only.
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateArgs {
    pub file: String,
    pub instances: Vec<NewInstance>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct Change {
    /// Path or "#index". A missing service such as "Lighting" is created.
    pub instance: String,
    /// A null value removes the property, restoring Studio's default.
    pub properties: Option<Map<String, Value>>,
    pub attributes: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetArgs {
    pub file: String,
    pub changes: Vec<Change>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteArgs {
    pub file: String,
    pub instances: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MoveArgs {
    pub file: String,
    pub instance: String,
    pub new_parent: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DuplicateArgs {
    pub file: String,
    pub instance: String,
    pub new_parent: Option<String>,
    /// Name for the copy. With count above 1 a number is appended.
    pub name: Option<String>,
    /// Number of copies, default 1.
    pub count: Option<usize>,
    /// Each copy is moved this much further than the last: rows, stairs, walls.
    pub offset: Option<[f32; 3]>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WriteScriptArgs {
    pub file: String,
    pub instance: String,
    pub source: String,
    pub allow_errors: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReplaceArgs {
    pub file: String,
    /// Exact text, case sensitive.
    pub find: String,
    pub replace: String,
    /// Only report what would change.
    pub dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BackupArgs {
    pub file: String,
    /// Backup path from list_backups. diff_project defaults to the newest.
    pub backup: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DirArgs {
    pub file: String,
    /// Folder for the .luau files.
    pub dir: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QueryArgs {
    pub query: String,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NameArg {
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LintArgs {
    pub source: String,
    pub kind: ScriptKind,
}

#[derive(Clone)]
pub struct VortexStudio {
    tool_router: rmcp::handler::server::router::tool::ToolRouter<Self>,
}

impl Default for VortexStudio {
    fn default() -> Self {
        Self::new()
    }
}

const INDEX: &str = "vortex-scripts.json";

fn chosen_backup(path: &Path, wanted: Option<&str>) -> Result<PathBuf, String> {
    let all = store::list_backups(path);
    match wanted {
        None => all
            .into_iter()
            .next()
            .ok_or("there are no backups yet".into()),
        Some(w) => {
            let w = store::normalize(w)?;
            all.into_iter()
                .find(|b| *b == w)
                .ok_or("not a backup of this project, see list_backups".into())
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LoadOpenArgs {
    /// Where to save the copy. Must not exist yet. Default: a new file in the cache folder.
    pub save_to: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ShotArgs {
    /// "editor" (default), "playtest" or "dialog".
    pub window: Option<String>,
    /// Default 1200. The picture is never upscaled.
    pub max_width: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClickArgs {
    /// "editor" or "playtest".
    pub window: String,
    pub x: f64,
    pub y: f64,
    /// Width of the screenshot x and y were read from. Omit for window pixels.
    pub shot_width: Option<u32>,
    /// "left" (default), "right" or "middle".
    pub button: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DragArgs {
    /// "editor" or "playtest".
    pub window: String,
    pub from_x: f64,
    pub from_y: f64,
    pub to_x: f64,
    pub to_y: f64,
    /// Width of the screenshot the points were read from. Omit for window pixels.
    pub shot_width: Option<u32>,
    pub button: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LookArgs {
    /// "editor" or "playtest".
    pub window: String,
    /// Mouse movement: positive turns right.
    pub dx: i32,
    /// Positive looks down.
    pub dy: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrollArgs {
    /// "editor" or "playtest".
    pub window: String,
    pub x: f64,
    pub y: f64,
    pub shot_width: Option<u32>,
    /// Wheel notches, positive is away from you (zoom in).
    pub notches: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct KeyArgs {
    /// "editor" or "playtest".
    pub window: String,
    /// One key or several held together: "w", "space", "w+space", "shift+w", "f5", "escape".
    pub keys: String,
    /// How long to hold, default 60 ms, at most 15000.
    pub hold_ms: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TypeArgs {
    /// "editor" or "playtest".
    pub window: String,
    /// Typed into whatever has focus. "\n" presses Enter.
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AssetListArgs {
    /// "images", "models" or "sounds".
    pub kind: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UploadImageArgs {
    /// A .png, .jpg or .webp file of at most 5 MB. Its file name becomes the asset's name.
    pub file: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UploadModelArgs {
    /// A .glb, .obj or .fbx file: static, at most 20 MB and 20,000 triangles.
    pub file: String,
    /// The texture image of an .obj or .fbx model.
    pub texture: Option<String>,
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// For after an action: failing to take the picture doesn't fail the action.
fn after(kind: Kind, note: &str) -> Result<CallToolResult, String> {
    Ok(picture(kind, 1200, note).unwrap_or_else(|e| {
        CallToolResult::success(vec![ContentBlock::text(format!("{note}No picture: {e}"))])
    }))
}

fn picture(kind: Kind, max_width: u32, note: &str) -> Result<CallToolResult, String> {
    let shot = live::screenshot(kind, max_width)?;
    let text = format!(
        "{note}Picture is {} px wide (window is {} px): pass shot_width={} with coordinates read from it.",
        shot.width, shot.client_width, shot.width
    );
    Ok(CallToolResult::success(vec![
        ContentBlock::image(base64(&shot.jpeg), "image/jpeg"),
        ContentBlock::text(text),
    ]))
}

#[tool_router]
impl VortexStudio {
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }

    #[tool(description = "Create a project like Studio's empty template.")]
    fn new_project(&self, Parameters(a): Parameters<NewProjectArgs>) -> ToolResult {
        let path = store::normalize(&a.file)?;
        if path.exists() && !a.overwrite.unwrap_or(false) {
            return Err(format!("{} exists, pass overwrite: true", path.display()));
        }
        save(
            &path,
            &edit::template(&new_id()),
            json!({ "created": true }),
        )
    }

    #[tool(
        description = "Instance counts and scripts of a project.",
        annotations(read_only_hint = true)
    )]
    fn project_info(&self, Parameters(a): Parameters<FileArg>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let mut classes = BTreeMap::<&str, usize>::new();
        for i in &d.instances {
            *classes.entry(&i.class).or_default() += 1;
        }
        let list: Vec<_> = scripts(&d)
            .map(|(i, s)| json!({ "path": path_of(&d, i), "lines": s.lines().count() }))
            .collect();
        Ok(pretty(
            &json!({ "format_version": crate::v10::VERSION, "instances": d.instances.len(), "classes": classes, "scripts": list }),
        ))
    }

    #[tool(
        description = "Every instance with its index, path and class.",
        annotations(read_only_hint = true)
    )]
    fn list_instances(&self, Parameters(a): Parameters<ListArgs>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let ids: Vec<usize> = match &a.root {
            Some(r) => edit::subtree(&d, resolve(&d, r)?),
            None => (0..d.instances.len()).collect(),
        };
        let lines: Vec<String> = ids
            .iter()
            .map(|&i| format!("#{i} {} [{}]", path_of(&d, i), d.instances[i].class))
            .collect();
        Ok(lines.join("\n"))
    }

    #[tool(
        description = "All properties and attributes of one instance. Properties not listed are at Studio's default.",
        annotations(read_only_hint = true)
    )]
    fn get_instance(&self, Parameters(a): Parameters<GetArgs>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let i = resolve(&d, &a.instance)?;
        Ok(pretty(&edit::view(
            &d,
            i,
            a.include_source.unwrap_or(false),
        )))
    }

    #[tool(
        description = "Find instances by class and/or name.",
        annotations(read_only_hint = true)
    )]
    fn find_instances(&self, Parameters(a): Parameters<FindArgs>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let ids = match &a.under {
            Some(u) => edit::subtree(&d, resolve(&d, u)?),
            None => (0..d.instances.len()).collect(),
        };
        let needle = a.name_contains.unwrap_or_default().to_lowercase();
        let hits: Vec<_> = ids
            .into_iter()
            .filter(|&i| a.class.as_ref().is_none_or(|c| &d.instances[i].class == c))
            .filter(|&i| d.instances[i].name().to_lowercase().contains(&needle))
            .map(|i| json!({ "index": i, "path": path_of(&d, i), "class": d.instances[i].class }))
            .collect();
        Ok(pretty(&json!({ "count": hits.len(), "results": hits })))
    }

    #[tool(
        description = "Source of a script.",
        annotations(read_only_hint = true)
    )]
    fn read_script(&self, Parameters(a): Parameters<GetArgs>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let i = resolve(&d, &a.instance)?;
        if !is_script(&d.instances[i].class) {
            return Err(format!("{} is not a script", a.instance));
        }
        Ok(d.instances[i].text("Source").unwrap_or("").to_string())
    }

    #[tool(
        description = "Find text in all scripts.",
        annotations(read_only_hint = true)
    )]
    fn search_scripts(&self, Parameters(a): Parameters<SearchArgs>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let needle = a.pattern.to_lowercase();
        let mut hits = Vec::new();
        for (i, source) in scripts(&d) {
            for (n, line) in source.lines().enumerate() {
                if !needle.is_empty() && line.to_lowercase().contains(&needle) {
                    hits.push(
                        json!({ "script": path_of(&d, i), "line": n + 1, "text": line.trim() }),
                    );
                }
            }
        }
        Ok(pretty(&json!({ "count": hits.len(), "matches": hits })))
    }

    #[tool(
        description = "Lint every script and flag duplicate sibling names.",
        annotations(read_only_hint = true)
    )]
    fn check_project(&self, Parameters(a): Parameters<FileArg>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let mut findings = Vec::new();
        let mut errors = 0;
        for (i, source) in scripts(&d) {
            let Some(kind) = kind_of(&d.instances[i].class) else {
                continue;
            };
            for f in lint::lint(source, kind) {
                errors += usize::from(f.severity == Severity::Error);
                findings.push(json!({ "script": path_of(&d, i), "finding": f }));
            }
        }
        let mut names = BTreeMap::<String, usize>::new();
        for i in 0..d.instances.len() {
            *names.entry(path_of(&d, i)).or_default() += 1;
        }
        for (path, n) in names.into_iter().filter(|(_, n)| *n > 1) {
            findings.push(json!({ "duplicate_name": path, "count": n }));
        }
        Ok(pretty(&json!({ "errors": errors, "findings": findings })))
    }

    #[tool(
        description = "Create any number of instances in one save. If one fails, nothing is saved."
    )]
    fn create_instances(&self, Parameters(a): Parameters<CreateArgs>) -> ToolResult {
        let (path, mut d) = edit::load(&a.file)?;
        let mut made = Vec::new();
        let mut notes = Vec::new();
        for n in a.instances {
            let parent = edit::resolve_or_service(&mut d, &n.parent)?;
            let mut inst = Instance::new(&n.class, Some(parent));
            edit::set_name(&mut inst, &n.name);
            if matches!(n.class.as_str(), "Part" | "SpawnLocation") {
                let mut base = Map::new();
                base.insert("Position".into(), json!([0, 0, 0]));
                base.insert("Size".into(), json!([4, 1, 2]));
                edit::apply_props(&mut inst, &base)?;
            }
            if let Some(p) = &n.properties {
                edit::apply_props(&mut inst, p)?;
            }
            if let Some(attrs) = &n.attributes {
                edit::apply_attrs(&mut inst, attrs)?;
            }
            if let Some(s) = &n.source {
                notes.extend(put_source(&mut inst, s, false)?);
            }
            d.instances.push(inst);
            let i = d.instances.len() - 1;
            made.push(format!("#{i} {}", path_of(&d, i)));
        }
        save(&path, &d, json!({ "created": made, "lint": notes }))
    }

    #[tool(
        description = "Change properties and attributes of any number of instances in one save."
    )]
    fn set_properties(&self, Parameters(a): Parameters<SetArgs>) -> ToolResult {
        let (path, mut d) = edit::load(&a.file)?;
        let mut touched = Vec::new();
        for c in a.changes {
            let i = edit::resolve_or_service(&mut d, &c.instance)?;
            if let Some(p) = &c.properties {
                if p.contains_key("Source") {
                    return Err("use write_script for Source".into());
                }
                edit::apply_props(&mut d.instances[i], p)?;
            }
            if let Some(attrs) = &c.attributes {
                edit::apply_attrs(&mut d.instances[i], attrs)?;
            }
            touched.push(edit::view(&d, i, false));
        }
        save(&path, &d, json!({ "updated": touched }))
    }

    #[tool(
        description = "Delete instances and everything below them.",
        annotations(destructive_hint = true)
    )]
    fn delete_instances(&self, Parameters(a): Parameters<DeleteArgs>) -> ToolResult {
        let (path, mut d) = edit::load(&a.file)?;
        let targets = a
            .instances
            .iter()
            .map(|s| resolve(&d, s))
            .collect::<Result<Vec<_>, _>>()?;
        let count = edit::delete(&mut d, &targets)?;
        save(&path, &d, json!({ "deleted": count }))
    }

    #[tool(description = "Move an instance under a new parent.")]
    fn move_instance(&self, Parameters(a): Parameters<MoveArgs>) -> ToolResult {
        let (path, mut d) = edit::load(&a.file)?;
        // create a missing service first so the indices below stay valid
        edit::resolve_or_service(&mut d, &a.new_parent)?;
        let i = resolve(&d, &a.instance)?;
        let parent = resolve(&d, &a.new_parent)?;
        let at = edit::move_to(&mut d, i, parent)?;
        save(&path, &d, json!({ "moved": path_of(&d, at) }))
    }

    #[tool(
        description = "Copy an instance and its children, optionally many times with a growing offset."
    )]
    fn duplicate_instance(&self, Parameters(a): Parameters<DuplicateArgs>) -> ToolResult {
        let (path, mut d) = edit::load(&a.file)?;
        if let Some(p) = &a.new_parent {
            edit::resolve_or_service(&mut d, p)?;
        }
        let i = resolve(&d, &a.instance)?;
        let parent = a
            .new_parent
            .as_deref()
            .map(|p| resolve(&d, p))
            .transpose()?;
        let roots = edit::duplicate(
            &mut d,
            i,
            parent,
            a.name.as_deref(),
            a.count.unwrap_or(1),
            a.offset.unwrap_or([0.0; 3]),
        )?;
        let made: Vec<_> = roots
            .iter()
            .map(|&r| format!("#{r} {}", path_of(&d, r)))
            .collect();
        save(&path, &d, json!({ "created": made }))
    }

    #[tool(description = "Replace a script's source. Linted first, refused on syntax errors.")]
    fn write_script(&self, Parameters(a): Parameters<WriteScriptArgs>) -> ToolResult {
        let (path, mut d) = edit::load(&a.file)?;
        let i = resolve(&d, &a.instance)?;
        let notes = put_source(
            &mut d.instances[i],
            &a.source,
            a.allow_errors.unwrap_or(false),
        )?;
        save(
            &path,
            &d,
            json!({ "updated": path_of(&d, i), "lint": notes }),
        )
    }

    #[tool(description = "Find and replace across every script.")]
    fn replace_in_scripts(&self, Parameters(a): Parameters<ReplaceArgs>) -> ToolResult {
        if a.find.is_empty() {
            return Err("find is empty".into());
        }
        let (path, mut d) = edit::load(&a.file)?;
        let planned: Vec<(usize, usize, String)> = scripts(&d)
            .filter(|(_, s)| s.contains(&a.find))
            .map(|(i, s)| {
                (
                    i,
                    s.matches(&a.find).count(),
                    s.replace(&a.find, &a.replace),
                )
            })
            .collect();
        let report: Vec<_> = planned
            .iter()
            .map(|(i, n, _)| json!({ "script": path_of(&d, *i), "replacements": n }))
            .collect();
        if a.dry_run.unwrap_or(false) || planned.is_empty() {
            return Ok(pretty(&json!({ "would_change": report })));
        }
        for (i, _, source) in planned {
            put_source(&mut d.instances[i], &source, false)?;
        }
        save(&path, &d, json!({ "changed": report }))
    }

    #[tool(description = "Write every script to .luau files in a folder, for external editing.")]
    fn export_scripts(&self, Parameters(a): Parameters<DirArgs>) -> ToolResult {
        let (_, d) = edit::load(&a.file)?;
        let dir = store::normalize(&a.dir)?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut index = BTreeMap::new();
        for (i, source) in scripts(&d) {
            let safe: String = path_of(&d, i)
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || " -_".contains(c) {
                        c
                    } else {
                        '.'
                    }
                })
                .collect();
            let suffix = match d.instances[i].class.as_str() {
                "Script" => ".server",
                "LocalScript" => ".client",
                _ => "",
            };
            let name = format!("{safe}~{i}{suffix}.luau");
            fs::write(dir.join(&name), source).map_err(|e| e.to_string())?;
            index.insert(name, path_of(&d, i));
        }
        fs::write(dir.join(INDEX), pretty(&json!(index))).map_err(|e| e.to_string())?;
        Ok(pretty(
            &json!({ "dir": dir.display().to_string(), "files": index }),
        ))
    }

    #[tool(description = "Read the .luau files from export_scripts back into the project.")]
    fn import_scripts(&self, Parameters(a): Parameters<DirArgs>) -> ToolResult {
        let (path, mut d) = edit::load(&a.file)?;
        let dir = store::normalize(&a.dir)?;
        let raw = fs::read_to_string(dir.join(INDEX))
            .map_err(|e| format!("run export_scripts first: {e}"))?;
        let index: BTreeMap<String, String> =
            serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let (mut updated, mut skipped) = (Vec::new(), Vec::new());
        for (name, target) in index {
            let plain = Path::new(&name)
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
            // the number after '~' is the instance index at export time
            let i = name
                .rsplit_once('~')
                .and_then(|(_, r)| r.split('.').next()?.parse::<usize>().ok());
            let i = i.filter(|&i| plain && i < d.instances.len() && path_of(&d, i) == target);
            match (i, fs::read_to_string(dir.join(&name))) {
                (Some(i), Ok(source)) => {
                    if d.instances[i].text("Source").unwrap_or("") != source {
                        put_source(&mut d.instances[i], &source, false)?;
                        updated.push(target);
                    }
                }
                _ => skipped.push(name),
            }
        }
        if updated.is_empty() {
            return Ok(pretty(&json!({ "updated": updated, "skipped": skipped })));
        }
        save(&path, &d, json!({ "updated": updated, "skipped": skipped }))
    }

    #[tool(
        description = "What changed compared with a backup.",
        annotations(read_only_hint = true)
    )]
    fn diff_project(&self, Parameters(a): Parameters<BackupArgs>) -> ToolResult {
        let (path, d) = edit::load(&a.file)?;
        let backup = chosen_backup(&path, a.backup.as_deref())?;
        let (_, old) = edit::load(&backup.display().to_string())?;
        Ok(pretty(
            &json!({ "against": backup.display().to_string(), "diff": edit::diff(&old, &d) }),
        ))
    }

    #[tool(
        description = "Backups of a project, newest first.",
        annotations(read_only_hint = true)
    )]
    fn list_backups(&self, Parameters(a): Parameters<FileArg>) -> ToolResult {
        let path = store::normalize(&a.file)?;
        let all: Vec<_> = store::list_backups(&path)
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        Ok(pretty(&json!({ "count": all.len(), "backups": all })))
    }

    #[tool(
        description = "Restore a backup. The current file is backed up first.",
        annotations(destructive_hint = true)
    )]
    fn restore_backup(&self, Parameters(a): Parameters<BackupArgs>) -> ToolResult {
        let path = store::normalize(&a.file)?;
        let wanted = a
            .backup
            .as_deref()
            .ok_or("pass the backup path from list_backups")?;
        let backup = chosen_backup(&path, Some(wanted))?;
        let (_, d) = edit::load(&backup.display().to_string())?;
        save(
            &path,
            &d,
            json!({ "restored": backup.display().to_string() }),
        )
    }

    #[tool(
        description = "Search Vortex's Luau API: services, classes, datatypes, members, globals, libraries and enums.",
        annotations(read_only_hint = true)
    )]
    fn api_search(&self, Parameters(a): Parameters<QueryArgs>) -> ToolResult {
        let hits = api::get().search(&a.query, a.limit.unwrap_or(25));
        if hits.is_empty() {
            return Ok(format!(
                "nothing matches {:?}. If Roblox has it, Vortex most likely doesn't. Try api_overview for what exists.",
                a.query
            ));
        }
        Ok(pretty(&json!(hits)))
    }

    #[tool(
        description = "Full reference for one service, class, datatype, enum or library, including inherited members.",
        annotations(read_only_hint = true)
    )]
    fn api_get(&self, Parameters(a): Parameters<NameArg>) -> ToolResult {
        let api = api::get();
        let name = a.name.trim();
        if let Some((lib, funcs)) = api.libraries.get_key_value(name) {
            return Ok(pretty(&json!({ "library": lib, "functions": funcs })));
        }
        if let Some((e, items)) = api.find_enum(name)
            && (name.starts_with("Enum.") || api.find_type(name).is_empty())
        {
            return Ok(pretty(&json!({
                "enum": format!("Enum.{e}"),
                "items": items,
                "unverified_items": api.enums_unverified.get(e),
            })));
        }
        let found = api.find_type(name);
        if found.is_empty() {
            return Err(format!(
                "{name:?} isn't part of Vortex's API. Use api_search to look around."
            ));
        }
        let out: Vec<Value> = found
            .into_iter()
            .map(|(kind, t)| {
                let members: Vec<Value> = api
                    .members_with_inherited(t)
                    .into_iter()
                    .map(|(owner, m)| {
                        let mut v = serde_json::to_value(m).unwrap_or_default();
                        if owner != t.name {
                            v["inherited_from"] = json!(owner);
                        }
                        v
                    })
                    .collect();
                let mut v = serde_json::to_value(t).unwrap_or_default();
                v["kind"] = json!(kind);
                v["members"] = json!(members);
                v
            })
            .collect();
        Ok(pretty(&json!(out)))
    }

    #[tool(
        description = "What exists in Vortex at a glance: services, creatable classes, datatypes, enums, globals, library functions and engine limits.",
        annotations(read_only_hint = true)
    )]
    fn api_overview(&self) -> ToolResult {
        let api = api::get();
        Ok(pretty(&json!({
            "about": api.about,
            "services": api.services.iter().map(|s| &s.name).collect::<Vec<_>>(),
            "creatable_classes": api.classes.iter().filter(|c| c.creatable).map(|c| &c.name).collect::<Vec<_>>(),
            "other_classes": api.classes.iter().filter(|c| !c.creatable).map(|c| &c.name).collect::<Vec<_>>(),
            "datatypes": api.datatypes.iter().map(|d| &d.name).collect::<Vec<_>>(),
            "enums": api.enums.keys().collect::<Vec<_>>(),
            "globals": api.globals.iter().map(|g| &g.name).collect::<Vec<_>>(),
            "libraries": api.libraries,
            "limits": api.limits,
        })))
    }

    #[tool(
        description = "Lint Luau for Vortex: syntax errors, Roblox APIs Vortex lacks, unknown services, classes and enums, and client or server only APIs used on the wrong side.",
        annotations(read_only_hint = true)
    )]
    fn lint_luau(&self, Parameters(a): Parameters<LintArgs>) -> ToolResult {
        let found = lint::lint(&a.source, a.kind);
        if found.is_empty() {
            return Ok("no problems found".into());
        }
        Ok(pretty(&json!(found)))
    }

    #[tool(
        description = "Which Studio windows are open (editor, playtest, file dialog).",
        annotations(read_only_hint = true)
    )]
    fn studio_status(&self) -> ToolResult {
        let open: Vec<Value> = live::windows()?
            .iter()
            .map(|w| json!({ "window": format!("{:?}", w.kind).to_lowercase(), "title": w.title }))
            .collect();
        Ok(pretty(
            &json!({ "running": !open.is_empty(), "windows": open }),
        ))
    }

    #[tool(
        description = "Load the place currently open in the running Studio, including unsaved changes: Studio exports a copy, and its path is returned for the other tools. It does not follow later changes, so call again to refresh."
    )]
    fn load_open_place(&self, Parameters(a): Parameters<LoadOpenArgs>) -> ToolResult {
        let dest = a.save_to.as_deref().map(store::normalize).transpose()?;
        let _guard = live::lock();
        let path = live::export_open_place(dest)?;
        let (_, doc) = edit::load(&path.display().to_string())?;
        let mut classes: BTreeMap<&str, usize> = BTreeMap::new();
        for i in &doc.instances {
            *classes.entry(i.class.as_str()).or_default() += 1;
        }
        let scripts: Vec<String> = scripts(&doc).map(|(i, _)| path_of(&doc, i)).collect();
        Ok(pretty(&json!({
            "file": path.display().to_string(),
            "instances": doc.instances.len(),
            "classes": classes,
            "scripts": scripts,
        })))
    }

    #[tool(
        description = "Open a .vrtx file in the running Studio. It replaces the place on screen with a new unsaved project, not linked to the online game. Returns a picture of the result."
    )]
    fn open_in_studio(&self, Parameters(a): Parameters<FileArg>) -> Result<CallToolResult, String> {
        let (path, _) = edit::load(&a.file)?;
        let _guard = live::lock();
        live::open_file(&path)?;
        std::thread::sleep(std::time::Duration::from_secs(5));
        after(
            Kind::Editor,
            "Check the picture: Studio may be asking about unsaved changes (ask the user before answering) or showing \"Create a game\" (their choice, or press Not now). ",
        )
    }

    #[tool(
        description = "Insert a .vrtx file's contents into the place that is open in Studio (Studio's Import Project). It adds, never replaces: anything already in the place gets duplicated, so the file should hold only new instances (e.g. new_project, delete the Baseplate and SpawnLocation, then create). The change is unsaved until the user saves."
    )]
    fn import_into_open_place(
        &self,
        Parameters(a): Parameters<FileArg>,
    ) -> Result<CallToolResult, String> {
        let (path, _) = edit::load(&a.file)?;
        let _guard = live::lock();
        live::import_into_open_place(&path)?;
        std::thread::sleep(std::time::Duration::from_secs(3));
        after(Kind::Editor, "Imported, the new instances are selected. ")
    }

    #[tool(
        description = "List the images, models or sounds on the user's Vortex account, with their asset ids. Uses the login of the Zen browser.",
        annotations(read_only_hint = true)
    )]
    fn list_assets(&self, Parameters(a): Parameters<AssetListArgs>) -> ToolResult {
        Ok(pretty(&web::request(web::list_path(&a.kind)?, &[])?))
    }

    #[tool(
        description = "Upload an image to the user's Vortex account and return the reply with its asset id, for ImageLabel.Image, Decal.Texture and so on. Set properties to the number; it is stored as Studio expects. Accounts hold at most 50 images. Upload only what the user asked for."
    )]
    fn upload_image(&self, Parameters(a): Parameters<UploadImageArgs>) -> ToolResult {
        let file = store::normalize(&a.file)?;
        web::check_upload(&file, &["png", "jpg", "jpeg", "webp"], 5)?;
        Ok(pretty(&web::request("/api/creator/assets/image", &[("file", &file)])?))
    }

    #[tool(
        description = "Upload a 3D model to the user's Vortex account and return the reply with its asset id, for MeshPart.MeshId. Upload only what the user asked for."
    )]
    fn upload_model(&self, Parameters(a): Parameters<UploadModelArgs>) -> ToolResult {
        let file = store::normalize(&a.file)?;
        web::check_upload(&file, &["glb", "obj", "fbx"], 20)?;
        let texture = a.texture.as_deref().map(store::normalize).transpose()?;
        let mut files: Vec<(&str, &Path)> = vec![("file", &file)];
        if let Some(texture) = &texture {
            web::check_upload(texture, &["png", "jpg", "jpeg"], 5)?;
            files.push(("texture", texture));
        }
        Ok(pretty(&web::request("/api/creator/assets/mesh", &files)?))
    }

    #[tool(
        description = "Press Play in Studio and wait for the playtest window. Returns a picture of the game. Script output appears in the editor's Output panel, see it with studio_screenshot."
    )]
    fn playtest_start(&self) -> Result<CallToolResult, String> {
        let _guard = live::lock();
        live::playtest_start()?;
        after(Kind::Playtest, "Playtest running. ")
    }

    #[tool(
        description = "Press Stop in Studio. Returns a picture of the editor, whose Output panel shows what the scripts printed."
    )]
    fn playtest_stop(&self) -> Result<CallToolResult, String> {
        let _guard = live::lock();
        live::playtest_stop()?;
        after(Kind::Editor, "Playtest stopped. ")
    }

    #[tool(
        description = "Picture of a Studio window. It may be covered, but on a hidden workspace it may not be drawing and the capture fails.",
        annotations(read_only_hint = true)
    )]
    fn studio_screenshot(
        &self,
        Parameters(a): Parameters<ShotArgs>,
    ) -> Result<CallToolResult, String> {
        let kind = Kind::parse(a.window.as_deref().unwrap_or("editor"))?;
        picture(kind, a.max_width.unwrap_or(1200), "")
    }

    #[tool(
        description = "Click in a Studio window. The user's real mouse is not moved. Never press Publish or confirm anything that discards or uploads work unless the user asked."
    )]
    fn studio_click(&self, Parameters(a): Parameters<ClickArgs>) -> ToolResult {
        let _guard = live::lock();
        live::click(
            Kind::parse(&a.window)?,
            (a.x, a.y),
            a.shot_width,
            a.button.as_deref().unwrap_or("left"),
        )?;
        Ok("clicked".into())
    }

    #[tool(description = "Drag with a mouse button held, e.g. to move a part by its handles.")]
    fn studio_drag(&self, Parameters(a): Parameters<DragArgs>) -> ToolResult {
        let _guard = live::lock();
        live::drag(
            Kind::parse(&a.window)?,
            (a.from_x, a.from_y),
            (a.to_x, a.to_y),
            a.shot_width,
            a.button.as_deref().unwrap_or("left"),
        )?;
        Ok("dragged".into())
    }

    #[tool(description = "Turn the camera, like holding right click and moving the mouse.")]
    fn studio_look(&self, Parameters(a): Parameters<LookArgs>) -> ToolResult {
        let _guard = live::lock();
        live::look(Kind::parse(&a.window)?, a.dx, a.dy)?;
        Ok("looked".into())
    }

    #[tool(description = "Scroll the mouse wheel at a point.")]
    fn studio_scroll(&self, Parameters(a): Parameters<ScrollArgs>) -> ToolResult {
        let _guard = live::lock();
        live::scroll(Kind::parse(&a.window)?, (a.x, a.y), a.shot_width, a.notches)?;
        Ok("scrolled".into())
    }

    #[tool(
        description = "Press or hold keys, e.g. walk in a playtest with keys=\"w\", hold_ms=1500."
    )]
    fn studio_key(&self, Parameters(a): Parameters<KeyArgs>) -> ToolResult {
        let _guard = live::lock();
        live::key(Kind::parse(&a.window)?, &a.keys, a.hold_ms.unwrap_or(60))?;
        Ok("pressed".into())
    }

    #[tool(
        description = "Type text into whatever has focus. To chat in a playtest, studio_click the chat box first and end the text with \\n."
    )]
    fn studio_type(&self, Parameters(a): Parameters<TypeArgs>) -> ToolResult {
        let _guard = live::lock();
        live::type_text(Kind::parse(&a.window)?, &a.text)?;
        Ok("typed".into())
    }
}

#[tool_handler(
    router = self.tool_router,
    instructions = "Tools for Vortex Studio 0.11 projects (.vrtx format 10) and Vortex's Luau API. \
File tools edit .vrtx files, not the open Studio window; load_open_place gets the open place as a file, import_into_open_place adds new things to it and open_in_studio shows a whole file as a new project. \
Live tools (studio_*, playtest_*) drive the running Studio on Linux/Wine/Hyprland; look at a studio_screenshot before and after clicking. Instances are addressed by path like Workspace/Model/Part, or by #index (indices change after delete or move). \
Prefer one batched create_instances or set_properties call over many. Vortex supports only a subset of the Roblox API: check with api_search before writing Luau. \
Every edit makes a backup. After edits the user must reopen the file in Studio and not save from an old window."
)]
impl ServerHandler for VortexStudio {}

/// 32 hex chars like Studio's project ids. Not cryptographic, it only has to be unique.
fn new_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for salt in 0..2u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(salt);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call<T: serde::de::DeserializeOwned>(
        f: impl FnOnce(&VortexStudio, Parameters<T>) -> ToolResult,
        args: Value,
    ) -> ToolResult {
        f(
            &VortexStudio::new(),
            Parameters(serde_json::from_value(args).unwrap()),
        )
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("g.vrtx").display().to_string();
        call(VortexStudio::new_project, json!({ "file": file })).unwrap();

        call(VortexStudio::create_instances, json!({ "file": file, "instances": [
            { "parent": "Workspace", "class": "Folder", "name": "Level" },
            { "parent": "Workspace/Level", "class": "Part", "name": "Step", "properties": { "Position": [0, 1, 0] } },
            { "parent": "ServerScriptService", "class": "Script", "name": "Main", "source": "print(\"hi\")\n" },
        ]})).unwrap();

        // a bad item anywhere in a batch saves nothing
        let before = fs::read(&file).unwrap();
        assert!(call(VortexStudio::create_instances, json!({ "file": file, "instances": [
            { "parent": "Workspace", "class": "Part", "name": "Ok" },
            { "parent": "ServerScriptService", "class": "Script", "name": "Bad", "source": "local x =" },
        ]})).is_err());
        assert_eq!(fs::read(&file).unwrap(), before);

        call(VortexStudio::duplicate_instance, json!({ "file": file, "instance": "Workspace/Level/Step", "name": "S", "count": 4, "offset": [0, 1, -3] })).unwrap();
        call(
            VortexStudio::replace_in_scripts,
            json!({ "file": file, "find": "hi", "replace": "yo" }),
        )
        .unwrap();
        let diff = call(VortexStudio::diff_project, json!({ "file": file })).unwrap();
        assert!(diff.contains("print(\\\"yo\\\")"), "{diff}");

        let out = dir.path().join("src").display().to_string();
        call(
            VortexStudio::export_scripts,
            json!({ "file": file, "dir": out }),
        )
        .unwrap();
        let script = fs::read_dir(&out)
            .unwrap()
            .flatten()
            .find(|e| e.path().extension().is_some_and(|x| x == "luau"))
            .unwrap();
        fs::write(script.path(), "print(2)\n").unwrap();
        call(
            VortexStudio::import_scripts,
            json!({ "file": file, "dir": out }),
        )
        .unwrap();
        assert_eq!(
            call(
                VortexStudio::read_script,
                json!({ "file": file, "instance": "ServerScriptService/Main" })
            )
            .unwrap(),
            "print(2)\n"
        );
    }
}
