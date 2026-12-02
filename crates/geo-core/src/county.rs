//! Minnesota's 87 counties.
//!
//! County Well Index (CWI) numbers counties 1..=87 alphabetically as MGS sorts
//! them (note "McLeod" = 43 sorts before "Mahnomen" = 44). These are *not* FIPS
//! codes. Source: CWI documentation page `county.asp` (see docs/DATA_NOTES.md §6).

/// Canonical names, indexed by CWI county code − 1.
pub const NAMES: [&str; 87] = [
    "Aitkin",
    "Anoka",
    "Becker",
    "Beltrami",
    "Benton",
    "Big Stone",
    "Blue Earth",
    "Brown",
    "Carlton",
    "Carver",
    "Cass",
    "Chippewa",
    "Chisago",
    "Clay",
    "Clearwater",
    "Cook",
    "Cottonwood",
    "Crow Wing",
    "Dakota",
    "Dodge",
    "Douglas",
    "Faribault",
    "Fillmore",
    "Freeborn",
    "Goodhue",
    "Grant",
    "Hennepin",
    "Houston",
    "Hubbard",
    "Isanti",
    "Itasca",
    "Jackson",
    "Kanabec",
    "Kandiyohi",
    "Kittson",
    "Koochiching",
    "Lac Qui Parle",
    "Lake",
    "Lake of the Woods",
    "Le Sueur",
    "Lincoln",
    "Lyon",
    "McLeod",
    "Mahnomen",
    "Marshall",
    "Martin",
    "Meeker",
    "Mille Lacs",
    "Morrison",
    "Mower",
    "Murray",
    "Nicollet",
    "Nobles",
    "Norman",
    "Olmsted",
    "Otter Tail",
    "Pennington",
    "Pine",
    "Pipestone",
    "Polk",
    "Pope",
    "Ramsey",
    "Red Lake",
    "Redwood",
    "Renville",
    "Rice",
    "Rock",
    "Roseau",
    "St. Louis",
    "Scott",
    "Sherburne",
    "Sibley",
    "Stearns",
    "Steele",
    "Stevens",
    "Swift",
    "Todd",
    "Traverse",
    "Wabasha",
    "Wadena",
    "Waseca",
    "Washington",
    "Watonwan",
    "Wilkin",
    "Winona",
    "Wright",
    "Yellow Medicine",
];

/// A Minnesota county, identified by its CWI code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct County(u8);

impl County {
    /// From a CWI county code (1..=87).
    pub fn from_cwi_code(code: u8) -> Option<Self> {
        (1..=87).contains(&code).then_some(Self(code))
    }

    /// Case-insensitive lookup that also accepts the directory slug
    /// ("Otter_Tail") and "Saint" for "St.".
    pub fn from_name(name: &str) -> Option<Self> {
        let want = normalize(name);
        NAMES
            .iter()
            .position(|n| normalize(n) == want)
            .map(|i| Self(i as u8 + 1))
    }

    pub fn cwi_code(self) -> u8 {
        self.0
    }

    pub fn name(self) -> &'static str {
        NAMES[self.0 as usize - 1]
    }

    /// Filesystem-safe name used for data directories: "Otter_Tail", "St_Louis".
    pub fn slug(self) -> String {
        self.name()
            .chars()
            .filter_map(|c| match c {
                ' ' => Some('_'),
                '.' => None,
                c => Some(c),
            })
            .collect()
    }

    pub fn all() -> impl Iterator<Item = County> {
        (1..=87).map(County)
    }
}

impl std::fmt::Display for County {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

fn normalize(s: &str) -> String {
    let s = s.trim().to_ascii_lowercase().replace('_', " ");
    let s = s
        .strip_prefix("saint ")
        .map(|r| format!("st {r}"))
        .unwrap_or(s);
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_match_cwi_county_table() {
        // Spot checks against CWI county.asp, including the McLeod/Mahnomen ordering
        // that a naive alphabetical sort gets wrong.
        for (code, name) in [
            (1, "Aitkin"),
            (19, "Dakota"),
            (27, "Hennepin"),
            (43, "McLeod"),
            (44, "Mahnomen"),
            (45, "Marshall"),
            (46, "Martin"),
            (56, "Otter Tail"),
            (59, "Pipestone"),
            (69, "St. Louis"),
            (87, "Yellow Medicine"),
        ] {
            assert_eq!(County::from_cwi_code(code).unwrap().name(), name);
        }
        assert!(County::from_cwi_code(0).is_none());
        assert!(County::from_cwi_code(88).is_none());
    }

    #[test]
    fn name_lookup_is_forgiving() {
        let ot = County::from_cwi_code(56).unwrap();
        for n in ["Otter Tail", "otter tail", "Otter_Tail", " OTTER TAIL "] {
            assert_eq!(County::from_name(n), Some(ot));
        }
        let stl = County::from_cwi_code(69).unwrap();
        for n in ["St. Louis", "St Louis", "Saint Louis", "St_Louis"] {
            assert_eq!(County::from_name(n), Some(stl));
        }
        assert_eq!(
            County::from_name("Lake of The Woods").map(|c| c.cwi_code()),
            Some(39)
        );
        assert_eq!(
            County::from_name("Lac qui Parle").map(|c| c.cwi_code()),
            Some(37)
        );
        assert!(County::from_name("Atlantis").is_none());
    }

    #[test]
    fn slugs_round_trip() {
        for c in County::all() {
            assert_eq!(County::from_name(&c.slug()), Some(c), "{}", c.slug());
        }
        assert_eq!(County::from_cwi_code(69).unwrap().slug(), "St_Louis");
    }
}
