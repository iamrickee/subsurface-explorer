//! CWI stratigraphy code → model mapping, one reviewable TOML file per county
//! (`data/mappings/<Slug>.toml`).
//!
//! `ingest mapping <County>` drafts the file from the codes that actually
//! occur in the county's wells, using the defaults below (from CWI v4
//! Appendix C.2, `data/raw/cwi/cwi_info/code_str.pdf`). A person then reviews
//! it and sets `reviewed = true`; `ingest build` uses only the file.

use anyhow::{Context, Result, bail, ensure};
use geo_core::package::Material;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

// ---------------------------------------------------------------- defaults

/// Every bedrock unit we might model in Minnesota, youngest (top) first.
/// A county's column is the subset its wells actually contain.
pub const MASTER_UNITS: &[(&str, &str)] = &[
    ("kret", "Cretaceous"),
    ("jura", "Jurassic (Hallock red beds)"),
    ("devo", "Devonian"),
    ("omaq", "Maquoketa–Dubuque"),
    ("ogal", "Galena Group"),
    ("odcr", "Decorah Shale"),
    ("opgw", "Platteville and Glenwood Formations"),
    ("ostp", "St. Peter Sandstone"),
    ("opdc", "Prairie du Chien Group"),
    ("cjdn", "Jordan Sandstone"),
    ("cstl", "St. Lawrence Formation"),
    ("ctcg", "Tunnel City Group"),
    ("cwoc", "Wonewoc Sandstone"),
    ("cecr", "Eau Claire Formation"),
    ("cmts", "Mt. Simon Sandstone"),
    ("pc", "Precambrian"),
];

/// Bedrock and special codes: (code, description, default assignment).
/// Assignment: a unit id, "upper/lower" for codes spanning two formations,
/// "bedrock" (formation unknown), or a material name.
const CODES: &[(&str, &str, &str)] = &[
    // Devonian
    ("DEVO", "Devonian, undifferentiated", "devo"),
    ("DCVA", "Cedar Valley Group", "devo"),
    ("DCVU", "Upper Cedar Valley", "devo"),
    ("DCUU", "U. Cedar Val.-Lithograph City Fm", "devo"),
    ("DCUM", "UCV-Coralville+Hinkle Mbr-LCF", "devo"),
    ("DCLC", "Little Cedar Fm (Chickasaw Mbr)", "devo"),
    ("DCVL", "Lower Cedar Valley", "devo"),
    ("DCLS", "Lower Cedar Valley-Spillville", "devo"),
    ("DCLP", "Lower Cedar Val.-Pinicon Ridge", "devo"),
    ("DCOM", "Cedar Valley-Maquoketa", "devo/omaq"),
    ("DCOG", "Cedar Valley-Galena", "devo/ogal"),
    ("DWAP", "Wapsipinicon Group", "devo"),
    ("DWPR", "Pinicon Ridge Fm", "devo"),
    ("DSPL", "Spillville Fm", "devo"),
    ("DPOM", "Pinicon Ridge-Maquoketa", "devo/omaq"),
    ("DSOM", "Spillville-Maquoketa", "devo/omaq"),
    ("DSOG", "Spillville-Galena", "devo/ogal"),
    // Ordovician
    ("OMAQ", "Maquoketa", "omaq"),
    ("OMQD", "Maquoketa-Dubuque", "omaq"),
    ("OMQG", "Maquoketa-Galena", "omaq/ogal"),
    ("ODUB", "Dubuque", "omaq"),
    ("ODGL", "Dubuque-Galena", "omaq/ogal"),
    ("OGGP", "Galena Group", "ogal"),
    ("OGVP", "Stewartville-Prosser", "ogal"),
    ("OGPC", "Prosser-Cummingsville", "ogal"),
    ("OGSC", "Stewartville-Cummingsville", "ogal"),
    ("OGSV", "Galena/Stewartville Mbr", "ogal"),
    ("OGPR", "Galena/Prosser Mbr", "ogal"),
    ("OGCM", "Galena/Cummingsville Mbr", "ogal"),
    ("OGSD", "Stewartville-Decorah", "ogal/odcr"),
    ("OGCD", "Cummingsville-Decorah", "ogal/odcr"),
    ("ODCR", "Decorah", "odcr"),
    ("ODPL", "Decorah-Platteville", "odcr/opgw"),
    ("ODPG", "Decorah-Platteville-Glenwood", "odcr/opgw"),
    ("OGDP", "Galena-Decorah-Platteville", "ogal/opgw"),
    ("OPVL", "Platteville", "opgw"),
    ("OPVC", "Platteville/Carimona Mbr", "opgw"),
    ("OPVM", "Platteville/Magnolia Mbr", "opgw"),
    ("OPVH", "Platteville/Hidden Falls Mbr", "opgw"),
    ("OPVF", "Platteville/Mifflin Mbr", "opgw"),
    ("OPVP", "Platteville/Pecatonica Mbr", "opgw"),
    ("OPGW", "Platteville-Glenwood", "opgw"),
    ("OPSP", "Platteville-St.Peter", "opgw/ostp"),
    ("OPVJ", "Platteville-Jordan", "opgw/cjdn"),
    ("OGWD", "Glenwood", "opgw"),
    ("OGSP", "Glenwood-St.Peter", "opgw/ostp"),
    ("OSTP", "St.Peter", "ostp"),
    ("OSPC", "St.Peter-Prairie du Chien", "ostp/opdc"),
    ("OSCJ", "St.Peter-Jordan", "ostp/cjdn"),
    ("OSCS", "St.Peter-St.Lawrence", "ostp/cstl"),
    ("OSCT", "St.Peter-Tunnel City", "ostp/ctcg"),
    ("OSCM", "St.Peter-Mt.Simon", "ostp/cmts"),
    ("OPDC", "Prairie du Chien Group", "opdc"),
    ("OPSH", "Shakopee Fm (Prairie du Chien)", "opdc"),
    ("OPWR", "Shakopee/Willow River Mbr", "opdc"),
    ("OPNR", "Shakopee/New Richmond Mbr", "opdc"),
    ("OPOD", "Oneota Fm (Prairie du Chien)", "opdc"),
    ("OPCJ", "Prairie du Chien-Jordan", "opdc/cjdn"),
    ("OPCS", "Prairie du Chien-St.Lawrence", "opdc/cstl"),
    ("OPCT", "Prairie du Chien-Tunnel City", "opdc/ctcg"),
    ("OPCW", "Prairie du Chien-Wonewoc", "opdc/cwoc"),
    ("OPCM", "Prairie du Chien-Mt.Simon", "opdc/cmts"),
    ("ORDO", "Ordovician, undifferentiated", "bedrock"),
    // Cambrian
    ("CJDN", "Jordan", "cjdn"),
    ("CJTC", "Jordan-Tunnel City", "cjdn/ctcg"),
    ("CJSL", "Jordan-St.Lawrence", "cjdn/cstl"),
    ("CJDW", "Jordan-Wonewoc", "cjdn/cwoc"),
    ("CJEC", "Jordan-Eau Claire", "cjdn/cecr"),
    ("CJMS", "Jordan-Mt.Simon", "cjdn/cmts"),
    ("CSTL", "St.Lawrence", "cstl"),
    ("CSLT", "St.Lawrence-Tunnel City", "cstl/ctcg"),
    ("CSLW", "St.Lawrence-Wonewoc", "cstl/cwoc"),
    ("CTCG", "Tunnel City Group", "ctcg"),
    ("CTLR", "Tunnel City/Lone Rock Fm", "ctcg"),
    ("CTCD", "Tunnel City/Davis Fm", "ctcg"),
    ("CLRE", "Lone Rock/Reno Mbr", "ctcg"),
    ("CLTM", "Lone Rock/Tomah Mbr", "ctcg"),
    ("CLBK", "Lone Rock/Birkmose Mbr", "ctcg"),
    ("CTMZ", "Tunnel City/Mazomanie Fm", "ctcg"),
    ("CTCW", "Tunnel City-Wonewoc", "ctcg/cwoc"),
    ("CTCE", "Tunnel City-Eau Claire", "ctcg/cecr"),
    ("CTCM", "Tunnel City-Mt.Simon", "ctcg/cmts"),
    ("CWOC", "Wonewoc Sandstone", "cwoc"),
    ("CWEC", "Wonewoc-Eau Claire", "cwoc/cecr"),
    ("CWMS", "Wonewoc-Mt.Simon", "cwoc/cmts"),
    ("CECR", "Eau Claire", "cecr"),
    ("CEBT", "Bonneterre Formation", "cecr"),
    ("CEMS", "Eau Claire-Mt.Simon", "cecr/cmts"),
    ("CMTS", "Mt.Simon", "cmts"),
    ("CAMB", "Cambrian, undifferentiated", "bedrock"),
    ("CMSH", "Mt.Simon-Hinckley", "cmts/pc"),
    ("CMFL", "Mt.Simon-Fond du Lac", "cmts/pc"),
    ("CMRC", "Mt.Simon-Red Clastics", "cmts/pc"),
    ("PCRG", "Pre-Croixan regolith", "pc"),
    ("PUDF", "Phanerozoic, undifferentiated", "bedrock"),
    // Cretaceous, Jurassic, western Paleozoic
    ("KRET", "Cretaceous, undifferentiated", "kret"),
    ("KCLR", "Coleraine", "kret"),
    ("KWND", "Windrow", "kret"),
    ("KWOS", "Windrow/Ostrander Mbr", "kret"),
    ("KWIH", "Windrow/Iron Hill Mbr", "kret"),
    ("KREG", "Cretaceous regolith", "kret"),
    ("KPRR", "Pierre Shale", "kret"),
    ("KNBR", "Niobrara", "kret"),
    ("KCRL", "Carlile Shale", "kret"),
    ("KCBH", "Carlile/Blue Hill Mbr", "kret"),
    ("KCFP", "Carlile/Fairport Mbr", "kret"),
    ("KCCD", "Carlile/Codell Sandstone Mbr", "kret"),
    ("KGRN", "Greenhorn", "kret"),
    ("KGRS", "Graneros Shale", "kret"),
    ("KDKT", "Dakota", "kret"),
    ("KDNB", "Dakota/Nishnabotna Mbr", "kret"),
    ("KDWB", "Dakota/Woodbury Mbr", "kret"),
    ("KSRC", "Split Rock Creek", "kret"),
    ("JURA", "Jurassic-Hallock Redbeds", "jura"),
    ("OSTW", "Stonewall", "bedrock"),
    ("OSTM", "Stoney Mountain", "bedrock"),
    ("ORRV", "Red River", "bedrock"),
    ("ORWN", "Red River-Winnipeg", "bedrock"),
    ("OWIN", "Winnipeg", "bedrock"),
    // Precambrian undivided (named P* units are handled by prefix below)
    // Newer member-level codes (MGS RI-65 nomenclature), from the current
    // online code list (data/raw/cwi/docs/str_code.txt) but not the 2017 PDF.
    ("DCGZ", "Coralville/Gizzard Crk Mbr", "devo"),
    ("DCIC", "Coralville/Iowa City Mbr", "devo"),
    ("DCRL", "Coralville Fm", "devo"),
    ("DLBA", "Little Cedar Fm/Bassett Mbr", "devo"),
    ("DLCB", "Little Cedar Fm/Chickasaw Shale + Bassett", "devo"),
    ("DLCD", "Little Cedar Fm", "devo"),
    ("DLCH", "Little Cedar Fm/Chickasaw Shale", "devo"),
    ("DLCK", "Lime Creek Fm", "devo"),
    ("DLGH", "Lithograph City Fm", "devo"),
    ("DLHE", "Little Cedar Fm/Hinkle + Eagle Center", "devo"),
    ("DLID", "Lithograph City/Idlewild Mbr", "devo"),
    ("DLOS", "Lithograph City/Osage Springs Mbr", "devo"),
    ("DPOG", "Pinicon Ridge-Galena", "devo/ogal"),
    (
        "DPSC",
        "Pinicon Ridge-Stewartville-Cummingsville",
        "devo/ogal",
    ),
    ("DSRK", "Shell Rock Fm", "devo"),
    ("ODCA", "Decorah/Carimona Mbr", "odcr"),
    ("ODSP", "Decorah-St. Peter", "odcr/ostp"),
    ("OGAP", "Galena-St. Peter", "ogal/ostp"),
    ("OGPD", "Galena/Prosser-Decorah", "ogal/odcr"),
    ("OOCV", "Oneota/Coon Valley Mbr", "opdc"),
    ("OOHC", "Oneota/Hager City Mbr", "opdc"),
    ("OPHF", "Platteville/Hidden Falls Mbr", "opgw"),
    ("OPMA", "Platteville/Magnolia Mbr", "opgw"),
    ("OPMG", "Platteville/McGregor Mbr", "opgw"),
    ("OPMI", "Platteville/Mifflin Mbr", "opgw"),
    ("OPPE", "Platteville/Pecatonica Mbr", "opgw"),
    ("OSPE", "St.Peter/Pigs Eye Mbr", "ostp"),
    ("OSTN", "St.Peter/Tonti Mbr", "ostp"),
    ("OWBI", "Winnipeg-Black Island Fm", "bedrock"),
    ("OWIB", "Winnipeg-Ice Box Fm", "bedrock"),
    ("PCUU", "Precambrian, undifferentiated", "pc"),
    ("PCCR", "Precambrian crystalline rocks", "pc"),
    ("PCMU", "Precambrian mafic/ultramafic rocks", "pc"),
    ("PEUD", "Early Proterozoic rocks undivided", "pc"),
    ("PAUD", "Archean rocks undivided", "pc"),
    ("PMHN", "Hinckley Sandstone", "pc"),
    ("PMFL", "Fond du Lac Formation", "pc"),
    ("PMHF", "Hinckley-Fond du Lac", "pc"),
    ("PESX", "Sioux Quartzite", "pc"),
    // Holocene and miscellaneous
    ("RMMF", "man-made fill", "fill"),
    ("RUUU", "Recent, undifferentiated", "sediment"),
    ("QUUU", "Pleistocene, undifferentiated", "sediment"),
    ("UREG", "weathering residuum, age unknown", "bedrock"),
    ("QBAA", "Quat. buried artesian aquifer", "coarse"),
    ("QBPA", "Quat. buried perched aquifer", "coarse"),
    ("QBUA", "Quat. buried unconfined aquifer", "coarse"),
    ("QWPA", "Quat. perched aquifer", "coarse"),
    ("QWTA", "Quat. water table aquifer", "coarse"),
    ("QTTA", "Quat. aquitard", "fine"),
    ("INDT", "indeterminate aquifer", "none"),
    ("BSMT", "basement (aquifer code)", "none"),
    ("MTPL", "multiple aquifer", "none"),
    ("NSAQ", "non-specified aquifer", "none"),
    ("NSQA", "non-specified Quaternary aquifer", "none"),
    ("NSBA", "non-specified bedrock aquifer", "none"),
    ("NA", "not applicable", "none"),
    ("NRCD", "no record", "none"),
    ("PITT", "pit", "none"),
    ("PVMT", "pavement", "none"),
    ("", "(no interpretation)", "none"),
];

/// Quaternary/Holocene texture letter (2nd character of Qxyz/Wxyz/Rxyz).
fn texture(x: char) -> Option<(&'static str, &'static str)> {
    Some(match x {
        'F' => ("sand", "coarse"),
        'G' => ("gravel", "coarse"),
        'H' => ("sand + gravel", "coarse"),
        'R' => ("sand + gravel + broken rock", "coarse"),
        'N' => ("silt + sand/gravel, no clay (silty sand)", "coarse"),
        'C' => ("clay", "fine"),
        'I' => ("silt", "fine"),
        'J' => ("clayey silt / silty clay", "fine"),
        'L' => ("clay + sand", "fine"),
        'W' => ("clay + sand + silt, pebble free", "fine"),
        'P' => ("clay + sand + silt, pebbly", "fine"),
        'T' => ("till", "fine"),
        'S' => ("peat, muck, organic", "organic"),
        'B' => ("boulders", "sediment"),
        'U' => ("deposit type unknown", "sediment"),
        _ => return None,
    })
}

fn colour(z: char) -> &'static str {
    match z {
        'B' => "brown",
        'G' => "gray/blue",
        'K' => "black",
        'R' => "red",
        'L' => "green",
        'O' => "orange",
        'W' => "white",
        'Y' => "yellow",
        _ => "colour unknown",
    }
}

/// Description and default assignment for any code.
pub fn default_for(code: &str) -> (String, String) {
    if let Some((_, d, a)) = CODES.iter().find(|(c, _, _)| *c == code) {
        return (d.to_string(), a.to_string());
    }
    let ch: Vec<char> = code.chars().collect();
    if ch.len() == 4
        && matches!(ch[0], 'Q' | 'W' | 'R')
        && let Some((t, m)) = texture(ch[1])
    {
        let age = if ch[0] == 'R' {
            "Holocene"
        } else {
            "Pleistocene"
        };
        return (format!("{age} {t}, {}", colour(ch[3])), m.to_string());
    }
    if ch.len() == 4 && ch[0] == 'P' {
        let era = match ch[1] {
            'A' => "Archean",
            'E' => "Early Proterozoic",
            'M' => "Middle Proterozoic",
            _ => "Precambrian",
        };
        return (format!("{era} rock (named unit)"), "pc".to_string());
    }
    ("unrecognised code".to_string(), "none".to_string())
}

// ---------------------------------------------------------------- the file

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitDef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surficial {
    /// Converted atlas layer, relative to data/derived/atlas/<Slug>/, without
    /// `.geojson`; or `statewide/d01_surficial` for the clipped statewide layer.
    pub layer: String,
    pub unit_field: String,
    pub desc_field: String,
    pub lith_field: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    county: String,
    reviewed: bool,
    /// Set to leave the county out (no package), with the reason shown in the app.
    #[serde(default)]
    exclude: Option<String>,
    #[serde(rename = "unit")]
    units: Vec<UnitDef>,
    surficial: Surficial,
    codes: BTreeMap<String, String>,
}

/// How one strat code is interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Assign {
    pub material: Material,
    /// Column unit indices (equal unless the code spans two formations);
    /// `NO_UNIT` for unconsolidated material and unknown-formation bedrock.
    pub unit: u8,
    pub unit_lower: u8,
}

pub struct Mapping {
    pub county: String,
    pub reviewed: bool,
    pub exclude: Option<String>,
    pub units: Vec<UnitDef>,
    pub surficial: Surficial,
    pub codes: HashMap<String, Assign>,
}

fn material_by_name(s: &str) -> Option<Material> {
    Some(match s {
        "none" => Material::None,
        "coarse" => Material::Coarse,
        "fine" => Material::Fine,
        "organic" => Material::Organic,
        "fill" => Material::Fill,
        "sediment" => Material::Sediment,
        "bedrock" => Material::Bedrock,
        _ => return None,
    })
}

impl Mapping {
    pub fn parse(text: &str) -> Result<Mapping> {
        use geo_core::package::NO_UNIT;
        let f: File = toml::from_str(text)?;
        ensure!(!f.units.is_empty(), "the column has no units");
        ensure!(
            f.units.len() < usize::from(geo_core::package::BEDROCK_TOP),
            "too many units"
        );
        let index: HashMap<&str, u8> = f
            .units
            .iter()
            .enumerate()
            .map(|(k, u)| (u.id.as_str(), k as u8))
            .collect();
        ensure!(
            index.len() == f.units.len(),
            "duplicate unit ids in the column"
        );
        for id in index.keys() {
            ensure!(
                material_by_name(id).is_none(),
                "unit id {id:?} clashes with a material name"
            );
        }
        let mut codes = HashMap::new();
        for (code, v) in &f.codes {
            let a = if let Some(m) = material_by_name(v) {
                Assign {
                    material: m,
                    unit: NO_UNIT,
                    unit_lower: NO_UNIT,
                }
            } else {
                let (upper, lower) = v.split_once('/').unwrap_or((v, v));
                let (Some(&u), Some(&l)) = (index.get(upper), index.get(lower)) else {
                    bail!(
                        "code {code}: {v:?} is not a material or a column unit (or upper/lower pair)"
                    );
                };
                ensure!(
                    u <= l,
                    "code {code}: {upper} must sit above {lower} in the column"
                );
                Assign {
                    material: Material::Bedrock,
                    unit: u,
                    unit_lower: l,
                }
            };
            codes.insert(code.clone(), a);
        }
        Ok(Mapping {
            county: f.county,
            reviewed: f.reviewed,
            exclude: f.exclude,
            units: f.units,
            surficial: f.surficial,
            codes,
        })
    }

    pub fn load(path: &Path) -> Result<Mapping> {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!("{} missing; draft it with `ingest mapping`", path.display())
        })?;
        Mapping::parse(&text).with_context(|| format!("in {}", path.display()))
    }
}

/// Write a draft mapping for the codes seen in a county: the column is every
/// master unit that at least `min_unit_intervals` intervals assign to (codes
/// pointing at a dropped unit fall back to "bedrock").
pub fn draft(
    county: &str,
    counts: &BTreeMap<String, usize>,
    surficial: &Surficial,
    min_unit_intervals: usize,
    generated: &str,
) -> String {
    let mut per_unit: HashMap<&str, usize> = HashMap::new();
    let defaults: BTreeMap<&String, (String, String)> =
        counts.keys().map(|c| (c, default_for(c))).collect();
    for (code, (_, a)) in &defaults {
        if material_by_name(a).is_none() {
            let (u, l) = a.split_once('/').unwrap_or((a, a));
            *per_unit
                .entry(MASTER_UNITS.iter().find(|m| m.0 == u).unwrap().0)
                .or_default() += counts[*code];
            if l != u {
                *per_unit
                    .entry(MASTER_UNITS.iter().find(|m| m.0 == l).unwrap().0)
                    .or_default() += counts[*code];
            }
        }
    }
    let column: Vec<&(&str, &str)> = MASTER_UNITS
        .iter()
        .filter(|(id, _)| per_unit.get(id).copied().unwrap_or(0) >= min_unit_intervals)
        .collect();
    let in_column = |id: &str| column.iter().any(|(c, _)| *c == id);

    let mut s = String::new();
    let _ = writeln!(s, "# CWI stratigraphy code mapping for {county} County.");
    let _ = writeln!(
        s,
        "# Drafted by `ingest mapping` on {generated} from the codes in the package"
    );
    let _ = writeln!(
        s,
        "# extent's wells; edit by hand, then set `reviewed = true`."
    );
    let _ = writeln!(
        s,
        "# Code meanings: CWI v4 Appendix C.2 (data/raw/cwi/cwi_info/code_str.pdf)."
    );
    let _ = writeln!(s, "county = {county:?}");
    let _ = writeln!(s, "reviewed = false\n");
    let _ = writeln!(
        s,
        "# Bedrock column, top (youngest) first. Quaternary sediments are not"
    );
    let _ = writeln!(
        s,
        "# units: each interval keeps a material (coarse/fine/...) instead."
    );
    for (id, name) in &column {
        let _ = writeln!(
            s,
            "[[unit]]\nid = {id:?}\nname = {name:?}  # {} intervals\n",
            per_unit[id]
        );
    }
    let _ = writeln!(s, "[surficial]");
    let _ = writeln!(s, "layer = {:?}", surficial.layer);
    let _ = writeln!(s, "unit_field = {:?}", surficial.unit_field);
    let _ = writeln!(s, "desc_field = {:?}", surficial.desc_field);
    let _ = writeln!(s, "lith_field = {:?}\n", surficial.lith_field);
    let _ = writeln!(
        s,
        "# Every code in the extent's logs, most frequent first within each group."
    );
    let _ = writeln!(
        s,
        "# Value: a material (coarse, fine, organic, fill, sediment, none), a unit"
    );
    let _ = writeln!(
        s,
        "# id, \"upper/lower\" for a code spanning two units, or \"bedrock\" for"
    );
    let _ = writeln!(
        s,
        "# bedrock of unknown formation. Comment: interval count, meaning."
    );
    let _ = writeln!(s, "[codes]");
    let group = |a: &str| match a {
        "coarse" | "fine" | "organic" | "fill" | "sediment" => 0,
        "none" => 2,
        _ => 1,
    };
    let mut rows: Vec<(usize, usize, &String, String, String)> = defaults
        .iter()
        .map(|(code, (desc, a))| {
            let mut a = a.clone();
            if material_by_name(&a).is_none() {
                let (u, l) = a
                    .split_once('/')
                    .map_or((a.clone(), a.clone()), |(u, l)| (u.into(), l.into()));
                a = match (in_column(&u), in_column(&l)) {
                    (true, true) if u == l => u,
                    (true, true) => format!("{u}/{l}"),
                    (true, false) => u,
                    (false, true) => l,
                    (false, false) => "bedrock".into(),
                };
            }
            (
                group(&a),
                usize::MAX - counts[*code],
                *code,
                a,
                desc.clone(),
            )
        })
        .collect();
    rows.sort();
    let titles = ["# Unconsolidated", "# Bedrock", "# No geologic information"];
    let mut last = usize::MAX;
    for (g, inv, code, a, desc) in rows {
        if g != last {
            let _ = writeln!(s, "\n{}", titles[g]);
            last = g;
        }
        let key = if code.chars().all(|c| c.is_ascii_alphanumeric()) && !code.is_empty() {
            code.clone()
        } else {
            format!("{code:?}")
        };
        let lhs = format!("{key} = {a:?}");
        let _ = writeln!(s, "{lhs:<24}# {:>6}  {desc}", usize::MAX - inv);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_core::package::NO_UNIT;

    fn surf() -> Surficial {
        Surficial {
            layer: "Surficial_geology/Surficial_geology_polygons".into(),
            unit_field: "unit".into(),
            desc_field: "Descriptn".into(),
            lith_field: "Lithology".into(),
        }
    }

    #[test]
    fn defaults_decode_quaternary_letters() {
        assert_eq!(
            default_for("QFUB"),
            ("Pleistocene sand, brown".into(), "coarse".into())
        );
        assert_eq!(default_for("QCUG").1, "fine");
        assert_eq!(default_for("QTUU").1, "fine");
        assert_eq!(default_for("RUUK").1, "sediment");
        assert_eq!(default_for("QSUK").1, "organic");
        assert_eq!(default_for("OSPC").1, "ostp/opdc");
        assert_eq!(default_for("PAMV").1, "pc");
        assert_eq!(default_for("MEDIUM").1, "none");
        // Every default points at a master unit or a material.
        for (code, _, a) in CODES {
            for part in a.split('/') {
                assert!(
                    material_by_name(part).is_some() || MASTER_UNITS.iter().any(|m| m.0 == part),
                    "{code}: {a}"
                );
            }
        }
    }

    #[test]
    fn draft_round_trips_and_trims_column() {
        let counts: BTreeMap<String, usize> = [
            ("QFUB", 100),
            ("QCUG", 80),
            ("OSTP", 50),
            ("OSPC", 10),
            ("OPDC", 40),
            ("CJDN", 30),
            ("DEVO", 1), // too rare: dropped from the column, falls back to "bedrock"
            ("", 7),
            ("NRCD", 2),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let text = draft("Test", &counts, &surf(), 3, "2026-12-02");
        let m = Mapping::parse(&text).unwrap();
        let ids: Vec<&str> = m.units.iter().map(|u| u.id.as_str()).collect();
        assert_eq!(ids, ["ostp", "opdc", "cjdn"]);
        assert!(!m.reviewed);
        assert_eq!(m.codes["QFUB"].material, Material::Coarse);
        assert_eq!(
            m.codes["OSPC"],
            Assign {
                material: Material::Bedrock,
                unit: 0,
                unit_lower: 1
            }
        );
        assert_eq!(
            m.codes["DEVO"],
            Assign {
                material: Material::Bedrock,
                unit: NO_UNIT,
                unit_lower: NO_UNIT
            }
        );
        assert_eq!(m.codes[""].material, Material::None);
        // Most frequent first within the unconsolidated group.
        assert!(text.find("QFUB").unwrap() < text.find("QCUG").unwrap());
    }

    #[test]
    fn rejects_bad_assignments() {
        let base = "county = \"T\"\nreviewed = true\n[[unit]]\nid = \"ostp\"\nname = \"a\"\n[[unit]]\nid = \"opdc\"\nname = \"b\"\n\
                    [surficial]\nlayer = \"x\"\nunit_field = \"u\"\ndesc_field = \"d\"\nlith_field = \"l\"\n[codes]\n";
        assert!(Mapping::parse(&format!("{base}OSTP = \"ostp\"\n")).is_ok());
        assert!(Mapping::parse(&format!("{base}OSTP = \"ostx\"\n")).is_err());
        assert!(Mapping::parse(&format!("{base}OSPC = \"opdc/ostp\"\n")).is_err()); // upside down
        assert!(Mapping::parse(&format!("{base}OSTP = \"ostp\"\nbogus = 1\n")).is_err());
    }
}
