//! The game data this port reads: the 26.3 datapack's overworld noise settings, density
//! functions and noise parameters, bundled in `data/worldgen-26.3.json` (written by
//! `worldgen26 extract-data` from the server jar).

use crate::df::{Df, Registry};
use crate::json::Json;
use crate::noise::NoiseParams;
use anyhow::{Context, Result, anyhow};
use std::io::Read;
use std::sync::OnceLock;

pub const BUNDLE_26_3: &str = include_str!("../data/worldgen-26.3.json");

/// The overworld's settings, parsed.
pub struct WorldData {
    pub reg: Registry,
    pub final_density: Df,
    pub barrier: Df,
    pub floodedness: Df,
    pub spread: Df,
    pub lava: Df,
    pub exclusion: Df,
    pub surface_level: Df,
    pub min_y: i32,
    pub height: i32,
    pub sea_level: i32,
}

impl WorldData {
    pub fn parse(bundle: &str) -> Result<WorldData> {
        let j = Json::parse(bundle)?;
        let mut reg = Registry::default();
        if let Some(Json::Obj(fields)) = j.get("density_function") {
            for (id, v) in fields {
                reg.functions.insert(id.clone(), Df::parse(v).with_context(|| format!("density function {id}"))?);
            }
        }
        if let Some(Json::Obj(fields)) = j.get("noise") {
            for (id, v) in fields {
                reg.noises.insert(id.clone(), NoiseParams::parse(v).with_context(|| format!("noise {id}"))?);
            }
        }
        let settings = j.get("noise_settings").and_then(|s| s.get("minecraft:overworld")).ok_or_else(|| anyhow!("no overworld noise settings"))?;
        let router = settings.get("noise_router").context("noise_router")?;
        let aq = settings.get("aquifers").context("aquifers")?;
        let df = |j: &Json, key: &str| -> Result<Df> { Df::parse(j.get(key).ok_or_else(|| anyhow!("missing {key}"))?) };
        let noise = settings.get("noise").context("noise")?;
        Ok(WorldData {
            final_density: df(router, "final_density")?,
            barrier: df(aq, "barrier")?,
            floodedness: df(aq, "fluid_level_floodedness")?,
            spread: df(aq, "fluid_level_spread")?,
            lava: df(aq, "lava")?,
            exclusion: df(aq, "exclusion")?,
            surface_level: df(aq, "surface_level")?,
            min_y: noise.get("min_y").and_then(Json::as_i32).context("min_y")?,
            height: noise.get("height").and_then(Json::as_i32).context("height")?,
            sea_level: settings.get("sea_level").and_then(Json::as_i32).context("sea_level")?,
            reg,
        })
    }

    /// The bundled 26.3 data (parsed once).
    pub fn v26_3() -> &'static WorldData {
        static DATA: OnceLock<WorldData> = OnceLock::new();
        DATA.get_or_init(|| WorldData::parse(BUNDLE_26_3).expect("the bundled 26.3 worldgen data parses"))
    }
}

/// The bundle from a server jar: every `data/minecraft/worldgen/density_function/**` and
/// `noise/*` file and `noise_settings/overworld.json`, as compact JSON (numbers as written).
pub fn bundle_from_jar(jar: &std::path::Path) -> Result<String> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(jar).with_context(|| format!("opening {}", jar.display()))?)?;
    let mut functions: Vec<(String, Json)> = Vec::new();
    let mut noises: Vec<(String, Json)> = Vec::new();
    let mut settings: Vec<(String, Json)> = Vec::new();
    let names: Vec<String> = zip.file_names().map(str::to_string).collect();
    for name in names {
        let Some(rest) = name.strip_prefix("data/minecraft/worldgen/") else { continue };
        let Some(rest) = rest.strip_suffix(".json") else { continue };
        let (kind, id) = match rest.split_once('/') {
            Some(p) => p,
            None => continue,
        };
        let target = match kind {
            "density_function" => &mut functions,
            "noise" => &mut noises,
            "noise_settings" if id == "overworld" => &mut settings,
            _ => continue,
        };
        let mut text = String::new();
        zip.by_name(&name)?.read_to_string(&mut text)?;
        target.push((format!("minecraft:{id}"), Json::parse(&text).with_context(|| format!("parsing {name}"))?));
    }
    functions.sort_by(|a, b| a.0.cmp(&b.0));
    noises.sort_by(|a, b| a.0.cmp(&b.0));
    // only what the overworld's settings reach (references followed to their closure)
    let mut keep: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut todo: Vec<&Json> = settings.iter().map(|(_, j)| j).collect();
    while let Some(j) = todo.pop() {
        match j {
            Json::Str(s) => {
                if !keep.contains(s)
                    && let Some((_, f)) = functions.iter().find(|(id, _)| id == s)
                {
                    keep.insert(s.clone());
                    todo.push(f);
                }
            }
            Json::Arr(a) => todo.extend(a.iter()),
            Json::Obj(fields) => todo.extend(fields.iter().map(|(_, v)| v)),
            _ => {}
        }
    }
    let functions: Vec<(String, Json)> = functions.into_iter().filter(|(id, _)| keep.contains(id)).collect();
    let bundle = Json::Obj(vec![
        ("density_function".to_string(), Json::Obj(functions)),
        ("noise".to_string(), Json::Obj(noises)),
        ("noise_settings".to_string(), Json::Obj(settings)),
    ]);
    // one entry per line keeps the committed file diffable
    let mut out = bundle.to_text();
    out = out.replace("},\"minecraft:", "},\n\"minecraft:");
    out.push('\n');
    Ok(out)
}
