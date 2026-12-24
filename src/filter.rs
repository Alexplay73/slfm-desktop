//! Advanced filter: text, type, permissions, sale, date, scope, sorting + CSV export.
use crate::model::Entry;
use chrono::{Datelike, Local, NaiveDate};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tri {
    Any,
    Yes,
    No,
}

impl Tri {
    pub fn label(self) -> &'static str {
        match self {
            Tri::Any => "Any",
            Tri::Yes => "Yes",
            Tri::No => "No",
        }
    }
    pub fn all() -> [Tri; 3] {
        [Tri::Any, Tri::Yes, Tri::No]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchMode {
    Contains,
    StartsWith,
    EndsWith,
    Exact,
    Wildcard,
    Regex,
}

impl MatchMode {
    pub fn label(self) -> &'static str {
        match self {
            MatchMode::Contains => "Contains (words AND)",
            MatchMode::StartsWith => "Starts with",
            MatchMode::EndsWith => "Ends with",
            MatchMode::Exact => "Exact",
            MatchMode::Wildcard => "Wildcard (* ?)",
            MatchMode::Regex => "Regex",
        }
    }
    pub fn all() -> [MatchMode; 6] {
        [
            MatchMode::Contains,
            MatchMode::StartsWith,
            MatchMode::EndsWith,
            MatchMode::Exact,
            MatchMode::Wildcard,
            MatchMode::Regex,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KindFilter {
    All,
    Items,
    Folders,
}

impl KindFilter {
    pub fn label(self) -> &'static str {
        match self {
            KindFilter::All => "All",
            KindFilter::Items => "Items only",
            KindFilter::Folders => "Folders only",
        }
    }
    pub fn all() -> [KindFilter; 3] {
        [KindFilter::All, KindFilter::Items, KindFilter::Folders]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaleFilter {
    Any,
    ForSale,
    NotForSale,
    Original,
    Copy,
    Contents,
}

impl SaleFilter {
    pub fn label(self) -> &'static str {
        match self {
            SaleFilter::Any => "All",
            SaleFilter::ForSale => "For sale",
            SaleFilter::NotForSale => "Not for sale",
            SaleFilter::Original => "Original",
            SaleFilter::Copy => "Copy",
            SaleFilter::Contents => "Contents",
        }
    }
    pub fn all() -> [SaleFilter; 6] {
        [
            SaleFilter::Any,
            SaleFilter::ForSale,
            SaleFilter::NotForSale,
            SaleFilter::Original,
            SaleFilter::Copy,
            SaleFilter::Contents,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Whole inventory (needs a scan)
    Inventory,
    /// Selected folder and everything below it (needs a scan)
    Subtree,
    /// Contents of the folder currently shown
    Listing,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::Inventory => "Whole inventory (scanned)",
            Scope::Subtree => "Selected folder + subtree (scanned)",
            Scope::Listing => "Current folder listing only",
        }
    }
    pub fn all() -> [Scope; 3] {
        [Scope::Inventory, Scope::Subtree, Scope::Listing]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortKey {
    Name,
    Type,
    Date,
    Perms,
    Path,
    Sale,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "Name",
            SortKey::Type => "Type",
            SortKey::Date => "Date",
            SortKey::Perms => "Perms",
            SortKey::Path => "Folder path",
            SortKey::Sale => "Sale",
        }
    }
    pub fn all() -> [SortKey; 6] {
        [
            SortKey::Name,
            SortKey::Type,
            SortKey::Date,
            SortKey::Perms,
            SortKey::Path,
            SortKey::Sale,
        ]
    }
}

pub const SL_TYPES: &[&str] = &[
    "Object",
    "Clothing",
    "Bodypart",
    "Texture",
    "Sound",
    "Animation",
    "Notecard",
    "LSLText",
    "LSLBytecode",
    "Landmark",
    "Gesture",
    "CallingCard",
    "Attachment",
    "SnapshotCategory",
    "Category",
    "RootCategory",
    "Trash",
    "LostAndFound",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Filter {
    // metin
    pub query: String,
    pub f_name: bool,
    pub f_desc: bool,
    pub f_creator: bool,
    pub f_uuid: bool,
    pub f_path: bool,
    pub mode: MatchMode,
    pub case_sensitive: bool,
    // scope / type
    pub scope: Scope,
    pub kind: KindFilter,
    pub types: BTreeSet<String>,
    pub hide_system_folders: bool,
    // permissions (items)
    pub req_c: Tri,
    pub req_m: Tri,
    pub req_t: Tri,
    // sale
    pub sale: SaleFilter,
    pub price_enabled: bool,
    pub price_min: i64,
    pub price_max: i64,
    // tarih
    pub date_from: String, // YYYY-MM-DD or empty
    pub date_to: String,
    // misc
    pub flags_nonzero: bool,
    pub asset_empty: bool,
    pub desc_present: Tri,
    pub creator_me: bool,
    pub creator_text: String,
    // sorting
    pub sort: SortKey,
    pub sort_desc: bool,
    pub folders_first: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Filter {
            query: String::new(),
            f_name: true,
            f_desc: true,
            f_creator: false,
            f_uuid: false,
            f_path: false,
            mode: MatchMode::Contains,
            case_sensitive: false,
            scope: Scope::Listing,
            kind: KindFilter::All,
            types: BTreeSet::new(),
            hide_system_folders: false,
            req_c: Tri::Any,
            req_m: Tri::Any,
            req_t: Tri::Any,
            sale: SaleFilter::Any,
            price_enabled: false,
            price_min: 0,
            price_max: 0,
            date_from: String::new(),
            date_to: String::new(),
            flags_nonzero: false,
            asset_empty: false,
            desc_present: Tri::Any,
            creator_me: false,
            creator_text: String::new(),
            sort: SortKey::Name,
            sort_desc: false,
            folders_first: true,
        }
    }
}

pub const PRESET_NAMES: &[&str] = &[
    "Full perms (CMT)",
    "No-copy items",
    "For sale",
    "Last 30 days",
    "Objects (mesh/prim)",
    "Clothing + body parts",
    "Animations",
    "Notecards & scripts",
    "Textures",
    "Created by me",
    "Empty description",
    "Empty asset UUID",
    "Hide system folders",
    "Transferable (T) items",
];

impl Filter {
    pub fn reset(&mut self) {
        let scope = self.scope;
        *self = Filter::default();
        self.scope = scope;
    }

    pub fn apply_preset(&mut self, i: usize) {
        self.reset();
        match i {
            0 => {
                self.req_c = Tri::Yes;
                self.req_m = Tri::Yes;
                self.req_t = Tri::Yes;
                self.kind = KindFilter::Items;
            }
            1 => {
                self.req_c = Tri::No;
                self.kind = KindFilter::Items;
            }
            2 => self.sale = SaleFilter::ForSale,
            3 => {
                self.date_from = days_ago(30);
                self.kind = KindFilter::Items;
            }
            4 => {
                self.types.insert("Object".into());
                self.kind = KindFilter::Items;
            }
            5 => {
                self.types.insert("Clothing".into());
                self.types.insert("Bodypart".into());
                self.kind = KindFilter::Items;
            }
            6 => {
                self.types.insert("Animation".into());
                self.kind = KindFilter::Items;
            }
            7 => {
                self.types.insert("Notecard".into());
                self.types.insert("LSLText".into());
                self.kind = KindFilter::Items;
            }
            8 => {
                self.types.insert("Texture".into());
                self.kind = KindFilter::Items;
            }
            9 => {
                self.creator_me = true;
                self.kind = KindFilter::Items;
            }
            10 => {
                self.desc_present = Tri::No;
                self.kind = KindFilter::Items;
            }
            11 => {
                self.asset_empty = true;
                self.kind = KindFilter::Items;
            }
            12 => {
                self.hide_system_folders = true;
                self.kind = KindFilter::Folders;
            }
            13 => {
                self.req_t = Tri::Yes;
                self.kind = KindFilter::Items;
            }
            _ => {}
        }
    }

    /// Is there any non-text (item specific) constraint?
    fn item_constraints(&self) -> bool {
        self.req_c != Tri::Any
            || self.req_m != Tri::Any
            || self.req_t != Tri::Any
            || self.sale != SaleFilter::Any
            || self.price_enabled
            || !self.date_from.trim().is_empty()
            || !self.date_to.trim().is_empty()
            || self.flags_nonzero
            || self.asset_empty
            || self.desc_present != Tri::Any
            || self.creator_me
            || !self.creator_text.trim().is_empty()
    }

    /// Does the filter constrain nothing at all? (folder view = plain listing)
    pub fn is_trivial(&self) -> bool {
        self.query.trim().is_empty()
            && self.kind == KindFilter::All
            && self.types.is_empty()
            && !self.hide_system_folders
            && !self.item_constraints()
    }

    pub fn compile(&self) -> Compiled {
        let q = self.query.trim().to_string();
        let cs = self.case_sensitive;
        let mut c = Compiled {
            tokens: Vec::new(),
            regex: None,
            valid: true,
            error: None,
            case_sensitive: cs,
            mode: self.mode,
            raw: String::new(),
        };
        if q.is_empty() {
            return c;
        }
        match self.mode {
            MatchMode::Regex => match RegexBuilder::new(&q).case_insensitive(!cs).build() {
                Ok(re) => c.regex = Some(re),
                Err(e) => {
                    c.valid = false;
                    c.error = Some(format!("invalid regex: {e}"));
                }
            },
            MatchMode::Wildcard => {
                let mut pat = String::from("^");
                for ch in q.chars() {
                    match ch {
                        '*' => pat.push_str(".*"),
                        '?' => pat.push('.'),
                        other => pat.push_str(&regex::escape(&other.to_string())),
                    }
                }
                pat.push('$');
                match RegexBuilder::new(&pat).case_insensitive(!cs).dot_matches_new_line(true).build() {
                    Ok(re) => c.regex = Some(re),
                    Err(e) => {
                        c.valid = false;
                        c.error = Some(format!("invalid wildcard: {e}"));
                    }
                }
            }
            MatchMode::Contains => {
                let base = if cs { q.clone() } else { q.to_lowercase() };
                c.tokens = base.split_whitespace().map(|s| s.to_string()).collect();
            }
            _ => {
                c.raw = if cs { q } else { q.to_lowercase() };
            }
        }
        c
    }
}

pub struct Compiled {
    pub tokens: Vec<String>,
    pub regex: Option<Regex>,
    pub valid: bool,
    pub error: Option<String>,
    case_sensitive: bool,
    mode: MatchMode,
    raw: String,
}

impl Default for Compiled {
    fn default() -> Self {
        Compiled {
            tokens: Vec::new(),
            regex: None,
            valid: true,
            error: None,
            case_sensitive: false,
            mode: MatchMode::Contains,
            raw: String::new(),
        }
    }
}

impl Compiled {
    fn is_match(&self, hay: &str) -> bool {
        if !self.valid {
            return false;
        }
        let lower;
        let h: &str = if self.case_sensitive {
            hay
        } else {
            lower = hay.to_lowercase();
            &lower
        };
        match self.mode {
            MatchMode::Contains => self.tokens.iter().all(|t| h.contains(t.as_str())),
            MatchMode::StartsWith => h.starts_with(self.raw.as_str()),
            MatchMode::EndsWith => h.ends_with(self.raw.as_str()),
            MatchMode::Exact => h.trim() == self.raw.as_str(),
            MatchMode::Wildcard | MatchMode::Regex => {
                self.regex.as_ref().map(|r| r.is_match(h)).unwrap_or(false)
            }
        }
    }
}

fn haystack(e: &Entry, f: &Filter) -> String {
    let mut out = String::new();
    if f.f_name {
        out.push_str(&e.name);
        out.push('\n');
    }
    if f.f_desc {
        out.push_str(&e.desc);
        out.push('\n');
    }
    if f.f_creator {
        out.push_str(&e.creator);
        out.push('\n');
    }
    if f.f_uuid {
        out.push_str(&e.id);
        out.push('\n');
        out.push_str(&e.asset);
        out.push('\n');
    }
    if f.f_path {
        out.push_str(&e.path);
        out.push('\n');
    }
    out
}

fn tri_ok(t: Tri, has: bool) -> bool {
    match t {
        Tri::Any => true,
        Tri::Yes => has,
        Tri::No => !has,
    }
}

/// Applies the filter and returns the sorted list of indices.
pub fn apply(f: &Filter, c: &Compiled, pool: &[Entry], agent: &str) -> Vec<usize> {
    let query_empty = f.query.trim().is_empty();
    let item_only = f.item_constraints();
    let from = parse_date(&f.date_from);
    let to = parse_date(&f.date_to);
    let ctext = f.creator_text.trim().to_lowercase();

    let mut idx: Vec<usize> = (0..pool.len())
        .filter(|&i| {
            let e = &pool[i];
            // kind filter
            match f.kind {
                KindFilter::Items if !e.is_item() => return false,
                KindFilter::Folders if !e.is_folder() => return false,
                _ => {}
            }
            if f.hide_system_folders && e.is_system_folder() {
                return false;
            }
            if !f.types.is_empty() && (!e.is_item() || !f.types.contains(&e.type_)) {
                return false;
            }
            if !query_empty {
                let hay = haystack(e, f);
                if !c.is_match(&hay) {
                    return false;
                }
            }
            if e.is_folder() {
                // item-only constraints exclude folders
                return !item_only;
            }
            // --- item constraints
            if !tri_ok(f.req_c, e.perms.contains('C')) || !tri_ok(f.req_m, e.perms.contains('M')) || !tri_ok(f.req_t, e.perms.contains('T')) {
                return false;
            }
            match f.sale {
                SaleFilter::Any => {}
                SaleFilter::ForSale => {
                    if !e.is_for_sale() {
                        return false;
                    }
                }
                SaleFilter::NotForSale => {
                    if e.is_for_sale() {
                        return false;
                    }
                }
                SaleFilter::Original | SaleFilter::Copy | SaleFilter::Contents => {
                    let want = match f.sale {
                        SaleFilter::Original => "original",
                        SaleFilter::Copy => "copy",
                        _ => "contents",
                    };
                    if !e.sale_type.eq_ignore_ascii_case(want) {
                        return false;
                    }
                }
            }
            if f.price_enabled {
                if !e.is_for_sale() {
                    return false;
                }
                let p = e.sale_price.unwrap_or(0);
                if p < f.price_min || (f.price_max > 0 && p > f.price_max) {
                    return false;
                }
            }
            if let Some(dfrom) = from {
                match e.created_date() {
                    Some(d) if d >= dfrom => {}
                    _ => return false,
                }
            }
            if let Some(dto) = to {
                match e.created_date() {
                    Some(d) if d <= dto => {}
                    _ => return false,
                }
            }
            if f.flags_nonzero && e.flags.unwrap_or(0) == 0 {
                return false;
            }
            if f.asset_empty && !e.asset_is_zero() {
                return false;
            }
            let desc_present = e.has_desc();
            if !tri_ok(f.desc_present, desc_present) {
                return false;
            }
            if f.creator_me && (agent.is_empty() || !e.creator.eq_ignore_ascii_case(agent)) {
                return false;
            }
            if !ctext.is_empty() && !e.creator.to_lowercase().contains(&ctext) {
                return false;
            }
            true
        })
        .collect();

    let key = |e: &Entry| -> String {
        match f.sort {
            SortKey::Name => e.name.to_lowercase(),
            SortKey::Type => e.type_label().to_lowercase(),
            SortKey::Date => e.created.clone(),
            SortKey::Perms => e.perms.clone(),
            SortKey::Path => e.path.to_lowercase(),
            SortKey::Sale => format!("{:08}", e.sale_price.unwrap_or(-1)),
        }
    };
    idx.sort_by(|&a, &b| {
        let ea = &pool[a];
        let eb = &pool[b];
        let ord = key(ea).cmp(&key(eb));
        if f.sort_desc { ord.reverse() } else { ord }
    });
    if f.folders_first {
        idx.sort_by_key(|&i| if pool[i].is_folder() { 0 } else { 1 });
    }
    idx
}

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    NaiveDate::parse_from_str(t, "%Y-%m-%d").ok()
}

pub fn days_ago(n: i64) -> String {
    let today = Local::now().date_naive();
    let d = today - chrono::Duration::days(n);
    format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day())
}

fn csv_cell(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Writes the rows as UTF-8 BOM CSV; returns the number of rows written.
pub fn export_csv(path: &Path, rows: &[&Entry]) -> std::io::Result<usize> {
    let mut f = std::fs::File::create(path)?;
    f.write_all(&[0xEF, 0xBB, 0xBF])?;
    writeln!(
        f,
        "Name,FolderPath,Kind,Type,InventoryType,Perms,Sale,Price,Created,Creator,Asset,UUID,Flags,Description"
    )?;
    for e in rows {
        let line = format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_cell(&e.name),
            csv_cell(&e.path),
            csv_cell(&e.kind),
            csv_cell(&e.type_),
            csv_cell(&e.inv_type),
            csv_cell(&e.perms),
            csv_cell(&e.sale_type),
            e.sale_price.unwrap_or(0),
            csv_cell(&e.created),
            csv_cell(&e.creator),
            csv_cell(&e.asset),
            csv_cell(&e.id),
            e.flags.unwrap_or(0),
            csv_cell(&e.desc)
        );
        writeln!(f, "{line}")?;
    }
    Ok(rows.len())
}
