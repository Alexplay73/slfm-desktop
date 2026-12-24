//! Inventory entry (folder or item) and helpers.
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

pub const ZERO_UUID: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub parent: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String, // "folder" | "item"
    #[serde(default)]
    pub ftype: String,
    #[serde(default)]
    pub desc_count: Option<i64>,
    #[serde(rename = "type", default)]
    pub type_: String,
    #[serde(default)]
    pub inv_type: String,
    #[serde(default)]
    pub perms: String,
    #[serde(default)]
    pub creator: String,
    #[serde(default)]
    pub asset: String,
    #[serde(default)]
    pub desc: String,
    #[serde(default)]
    pub sale_type: String,
    #[serde(default)]
    pub sale_price: Option<i64>,
    #[serde(default)]
    pub flags: Option<i64>,
    #[serde(default)]
    pub created: String,
    /// Item: path of the folder it lives in ("/Clothing/Maitreya").
    /// Folder: the folder's own path ("/Clothing"). Empty for the root.
    #[serde(default)]
    pub path: String,
}

impl Entry {
    pub fn is_folder(&self) -> bool {
        self.kind == "folder"
    }
    pub fn is_item(&self) -> bool {
        self.kind == "item"
    }
    pub fn type_label(&self) -> &str {
        if self.is_folder() {
            "KLS"
        } else if self.type_.is_empty() {
            "?"
        } else {
            &self.type_
        }
    }
    pub fn created_date(&self) -> Option<NaiveDate> {
        let s = self.created.get(..10)?;
        NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
    }
    pub fn created_short(&self) -> String {
        self.created.get(..10).unwrap_or("").to_string()
    }
    pub fn is_for_sale(&self) -> bool {
        self.is_item() && !self.sale_type.is_empty() && !self.sale_type.eq_ignore_ascii_case("not")
    }
    pub fn sale_label(&self) -> String {
        if !self.is_item() {
            return String::new();
        }
        if self.is_for_sale() {
            format!("{} · L${}", self.sale_type, self.sale_price.unwrap_or(0))
        } else {
            "—".to_string()
        }
    }
    pub fn is_system_folder(&self) -> bool {
        self.is_folder() && !self.ftype.is_empty() && !self.ftype.eq_ignore_ascii_case("none")
    }
    /// Is the description really set? SL's "(No Description)" placeholder counts as empty.
    pub fn has_desc(&self) -> bool {
        let d = self.desc.trim();
        !d.is_empty() && !d.eq_ignore_ascii_case("(No Description)")
    }
    pub fn asset_is_zero(&self) -> bool {
        self.asset == ZERO_UUID || self.asset.is_empty()
    }
    /// Joins a folder path with a child name.
    pub fn join(parent_path: &str, name: &str) -> String {
        let p = parent_path.trim_end_matches('/');
        format!("{p}/{name}")
    }
    /// Does this entry live at or below the given folder path?
    pub fn under_path(&self, prefix: &str) -> bool {
        let pre = prefix.trim_end_matches('/');
        if pre.is_empty() {
            return true;
        }
        let p = if self.is_folder() { self.path.as_str() } else { self.path.as_str() };
        p == pre || p.starts_with(&format!("{pre}/"))
    }
}
