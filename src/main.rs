//! SLFM Desktop — inventory manager for Second Life / OpenSim (Rust + egui).
//! Bridge: %LOCALAPPDATA%\hermes\slfm\bin\bridge\Bridge.dll (LibreMetaverse, JSON-lines).
//!
//! Usage:
//!   slfm-desktop.exe                 open the GUI
//!   slfm-desktop.exe --scan          open the GUI and scan the whole inventory on connect
//!   slfm-desktop.exe --creds <json>  use another credentials file
//!   slfm-desktop.exe --shot <png>    open the GUI, save a screenshot once loaded, then exit
//!   slfm-desktop.exe --selftest      headless: connect, scan, exercise filters and CSV
mod app;
mod bridge;
mod filter;
mod model;

use egui::{self};
use filter::{Filter, Scope};
use model::Entry;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn print_help() {
    println!(
        "slfm-desktop — inventory manager for Second Life / OpenSim (Rust + egui)\n\
         \n  --creds <file>    credentials file (default: %LOCALAPPDATA%\\hermes\\slfm\\default.json)\n  \
           --auto            skip the login screen and connect with the saved credentials\n  \
           --scan            scan the whole inventory on start\n  \
           --shot <png>      save a screenshot and exit\n  \
           --selftest        headless connect/scan/filter/CSV test\n  \
           --csv <file>      CSV output path for --selftest\n  \
           --preset <n>      start with preset n applied (whole-inventory scope)\n  \
           --write-test      headless: mkdir/copy/rename/delete a temp folder, then clean up\n  \
           --text-test <id>  headless: download a notecard/script by item UUID and open it in Notepad\n"
    );
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut shot: Option<PathBuf> = None;
    let mut creds: Option<PathBuf> = None;
    let mut csv_out: Option<PathBuf> = None;
    let mut auto_scan = false;
    let mut selftest = false;
    let mut preset: Option<usize> = None;
    let mut write_test = false;
    let mut auto_connect = false;
    let mut text_test: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--shot" => {
                i += 1;
                shot = args.get(i).map(PathBuf::from);
            }
            "--creds" => {
                i += 1;
                creds = args.get(i).map(PathBuf::from);
            }
            "--csv" => {
                i += 1;
                csv_out = args.get(i).map(PathBuf::from);
            }
            "--scan" => auto_scan = true,
            "--auto" => auto_connect = true,
            "--text-test" => {
                i += 1;
                text_test = args.get(i).cloned();
            }
            "--write-test" => {
                write_test = true;
            }
            "--preset" => {
                i += 1;
                preset = args.get(i).and_then(|s| s.parse::<usize>().ok());
            }
            "--selftest" => selftest = true,
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            _ => {}
        }
        i += 1;
    }
    let explicit_creds = creds.is_some();
    let creds_path = creds.unwrap_or_else(bridge::default_creds);
    let dll = bridge::default_dll();

    if selftest {
        let code = run_selftest(&creds_path, &dll, csv_out.as_deref());
        std::process::exit(code);
    }
    if write_test {
        let code = run_write_test(&creds_path, &dll);
        std::process::exit(code);
    }
    if let Some(id) = text_test.clone() {
        let code = run_text_test(&creds_path, &dll, &id);
        std::process::exit(code);
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1500.0, 900.0])
            .with_min_inner_size([1100.0, 620.0])
            .with_title("SLFM Desktop — inventory manager for Second Life / OpenSim"),
        ..Default::default()
    };
    let app_creds = Some(creds_path);
    let auto_connect = auto_connect || explicit_creds;
    eframe::run_native(
        "slfm-desktop",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, shot.clone(), app_creds.clone(), auto_scan, preset, auto_connect)))),
    )
}

/// Headless test: connect, list the root, BFS scan, run the presets and text searches, write CSV.
fn run_selftest(creds: &Path, dll: &Path, csv_out: Option<&Path>) -> i32 {
    println!("== selftest ==\ncreds: {}", creds.display());
    let t0 = Instant::now();
    let mut b = match bridge::Bridge::start(creds, dll) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("CONNECTION ERROR: {e}");
            return 1;
        }
    };
    let ready = b.ready.clone();
    let agent = ready.get("agent").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let root = ready.get("root").and_then(|v| v.as_str()).unwrap_or("").to_string();
    println!(
        "ready: {} | {} | root={} | login {:.1} sn",
        ready.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
        ready.get("uri").and_then(|v| v.as_str()).unwrap_or("?"),
        root,
        t0.elapsed().as_secs_f64()
    );

    // root listing
    let root_list = match b.call("list", json!({"folder": "root"})) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("list(root) error: {e}");
            b.close();
            return 1;
        }
    };
    let root_name = root_list.pointer("/folder/name").and_then(|v| v.as_str()).unwrap_or("My Inventory").to_string();
    println!("root: {root_name} | first listing has {} entries", root_list.get("count").and_then(|v| v.as_u64()).unwrap_or(0));

    // ---- BFS tarama
    let t_scan = Instant::now();
    let mut folders: Vec<Entry> = vec![Entry {
        id: root.clone(),
        name: root_name.clone(),
        kind: "folder".into(),
        ftype: "RootCategory".into(),
        path: String::new(),
        ..Default::default()
    }];
    let mut paths: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    paths.insert(root.clone(), String::new());
    let mut queue: VecDeque<String> = VecDeque::from(vec![root.clone()]);
    let mut visited: HashSet<String> = HashSet::new();
    let mut items: Vec<Entry> = Vec::new();
    let mut folders_done = 0usize;
    let mut errors = 0usize;
    while let Some(fid) = queue.pop_front() {
        if !visited.insert(fid.clone()) {
            continue;
        }
        let send_id = if fid == root { "root".to_string() } else { fid.clone() };
        let res = match b.call("list", json!({"folder": send_id})) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("list({fid}) error: {e}");
                errors += 1;
                continue;
            }
        };
        if res.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            eprintln!("list({fid}) ok=false: {res}");
            errors += 1;
            continue;
        }
        folders_done += 1;
        let parent_path = paths.get(&fid).cloned().unwrap_or_default();
        let raw: Vec<Entry> = res
            .get("entries")
            .and_then(|e| serde_json::from_value(e.clone()).ok())
            .unwrap_or_default();
        for mut e in raw {
            e.parent = fid.clone();
            if e.is_folder() {
                e.path = Entry::join(&parent_path, &e.name);
                paths.insert(e.id.clone(), e.path.clone());
                if !visited.contains(&e.id) {
                    queue.push_back(e.id.clone());
                }
                folders.push(e);
            } else {
                e.path = parent_path.clone();
                items.push(e);
            }
        }
        if folders_done % 200 == 0 {
            println!("  … {folders_done} folders, {} items, queue {}, {:.1} s", items.len(), queue.len(), t_scan.elapsed().as_secs_f64());
        }
    }
    let scan_s = t_scan.elapsed().as_secs_f64();
    println!(
        "scan: {folders_done} folders, {} items · {:.1} s ({:.2} s/folder) · {errors} errors",
        items.len(),
        scan_s,
        if folders_done > 0 { scan_s / folders_done as f64 } else { 0.0 }
    );

    // ---- distributions
    let mut hist: std::collections::BTreeMap<String, usize> = Default::default();
    for it in &items {
        *hist.entry(it.type_.clone()).or_default() += 1;
    }
    let mut hv: Vec<_> = hist.into_iter().collect();
    hv.sort_by(|a, b| b.1.cmp(&a.1));
    println!("type distribution: {:?}", &hv[..hv.len().min(12)]);
    let mut perms: std::collections::BTreeMap<String, usize> = Default::default();
    for it in &items {
        *perms.entry(it.perms.clone()).or_default() += 1;
    }
    let mut pv: Vec<_> = perms.into_iter().collect();
    pv.sort_by(|a, b| b.1.cmp(&a.1));
    println!("permission distribution: {:?}", &pv[..pv.len().min(10)]);
    let sale_n = items.iter().filter(|i| i.is_for_sale()).count();
    let zero_asset = items.iter().filter(|i| i.asset_is_zero()).count();
    let dated = items.iter().filter(|i| i.created_date().is_some()).count();
    let with_desc = items.iter().filter(|i| i.has_desc()).count();
    let flags_nz = items.iter().filter(|i| i.flags.unwrap_or(0) != 0).count();
    println!("for sale: {sale_n} · empty asset: {zero_asset} · dated: {dated} · with description: {with_desc} · flags≠0: {flags_nz}");

    // ---- pool + preset runs (scope: whole inventory)
    let mut pool: Vec<Entry> = folders.clone();
    pool.extend(items.iter().cloned());
    println!("pool: {} entries ({} folders + {} items)", pool.len(), folders.len(), items.len());

    for (i, name) in filter::PRESET_NAMES.iter().enumerate() {
        let mut f = Filter::default();
        f.scope = Scope::Inventory;
        f.apply_preset(i);
        let c = f.compile();
        let idx = filter::apply(&f, &c, &pool, &agent);
        let shown: Vec<String> = idx.iter().take(3).map(|&k| pool[k].name.clone()).collect();
        println!("preset [{i:>2}] {name:<28} -> {:>6} results  e.g. {:?}", idx.len(), shown);
    }

    // ---- text searches
    let searches: [(&str, filter::MatchMode, &str); 4] = [
        ("maitreya", filter::MatchMode::Contains, "contains"),
        ("*shoe*", filter::MatchMode::Wildcard, "wildcard"),
        ("^Notecard", filter::MatchMode::Regex, "regex"),
        ("Sistem", filter::MatchMode::StartsWith, "starts with"),
    ];
    for (q, mode, label) in searches {
        let mut f = Filter::default();
        f.scope = Scope::Inventory;
        f.query = q.to_string();
        f.mode = mode;
        f.f_path = true;
        let c = f.compile();
        let idx = filter::apply(&f, &c, &pool, &agent);
        println!("search ({label}) {q:?} -> {} results", idx.len());
        for &k in idx.iter().take(3) {
            println!("     · {} [{}] {}", pool[k].name, pool[k].type_label(), pool[k].path);
        }
    }

    // ---- combined filter: no-copy + created in 2026 or later
    let mut f = Filter::default();
    f.scope = Scope::Inventory;
    f.req_c = filter::Tri::No;
    f.kind = filter::KindFilter::Items;
    f.date_from = "2026-01-01".to_string();
    f.sort = filter::SortKey::Date;
    f.sort_desc = true;
    let c = f.compile();
    let idx = filter::apply(&f, &c, &pool, &agent);
    println!(
        "combined (no-copy + created 2026+, date↓) -> {} results; first 3: {:?}",
        idx.len(),
        idx.iter().take(3).map(|&k| format!("{} {}", pool[k].created_short(), pool[k].name)).collect::<Vec<_>>()
    );

    // ---- CSV
    let rows: Vec<&Entry> = idx.iter().map(|&k| &pool[k]).collect();
    let tmp = std::env::temp_dir().join("slfm-selftest.csv");
    let out = csv_out.unwrap_or(&tmp);
    match filter::export_csv(out, &rows) {
        Ok(n) => {
            let lines = std::fs::read_to_string(out).map(|s| s.lines().count()).unwrap_or(0);
            println!("CSV: {n} rows written ({lines} lines in file) -> {}", out.display());
        }
        Err(e) => println!("CSV error: {e}"),
    }

    // ---- save the GUI cache (the GUI loads it instantly on start)
    {
        let cache_dir = bridge::creds_dir().join("cache");
        let _ = std::fs::create_dir_all(&cache_dir);
        let path = cache_dir.join(format!("scan-{agent}.json"));
        let payload = json!({
            "saved": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            "partial": false,
            "folders": folders,
            "items": items,
        });
        match std::fs::write(&path, serde_json::to_string(&payload).unwrap_or_default()) {
            Ok(_) => println!("cache written: {} ({} bytes)", path.display(), std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)),
            Err(e) => println!("could not write cache: {e}"),
        }
    }

    match b.call("ping", json!({})) {
        Ok(v) => println!("ping: {v}"),
        Err(e) => println!("ping error: {e}"),
    }
    b.close();
    println!("== selftest bitti: {:.1} sn ==", t0.elapsed().as_secs_f64());
    0
}

/// Headless check for the "Open in Notepad" path: download a notecard / script by item UUID,
/// write the text file and launch Notepad on it.
fn run_text_test(creds: &Path, dll: &Path, id: &str) -> i32 {
    println!("== text-test == item {id}");
    let mut b = match bridge::Bridge::start(creds, dll) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("CONNECTION ERROR: {e}");
            return 1;
        }
    };
    let res = b.call("readasset", json!({ "id": id }));
    b.close();
    let v = match res {
        Ok(v) => v,
        Err(e) => {
            eprintln!("readasset error: {e}");
            return 1;
        }
    };
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        eprintln!("readasset failed: {v}");
        return 1;
    }
    let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("item").to_string();
    let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("Notecard").to_string();
    let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
    let bytes = v.get("bytes").and_then(|x| x.as_u64()).unwrap_or(0);
    match app::write_text_file(&name, &kind, text) {
        Ok(path) => {
            println!("{kind} '{name}' · {bytes} bytes · {} text chars -> {}", text.chars().count(), path.display());
            println!("first line: {}", text.lines().next().unwrap_or(""));
            match app::open_in_notepad(&path) {
                Ok(_) => println!("notepad launched"),
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Write test: create a temp folder in the root, copy an item into it, rename it, then delete it.
/// Writes to the server and leaves the inventory as it found it (the temp folder is removed).
fn jv(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e}),
    }
}

fn run_write_test(creds: &Path, dll: &Path) -> i32 {
    println!("== write-test == (creates and deletes a temporary folder in the inventory)");
    let mut b = match bridge::Bridge::start(creds, dll) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("CONNECTION ERROR: {e}");
            return 1;
        }
    };
    let mut fails = 0;
    let name = format!("SLFM-TEST-{}", chrono::Local::now().format("%H%M%S"));
    let mk = jv(b.call("mkdir", json!({"parent": "root", "name": name})));
    println!("1) mkdir {name}: {mk}");
    let folder_id = mk.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if folder_id.is_empty() {
        fails += 1;
    }

    // did it show up in the root listing?
    let root_list = jv(b.call("list", json!({"folder": "root"})));
    let entries: Vec<Entry> = root_list
        .get("entries")
        .and_then(|e| serde_json::from_value(e.clone()).ok())
        .unwrap_or_default();
    let seen = entries.iter().any(|e| e.id == folder_id);
    println!("2) visible in root listing: {seen}");
    if !seen {
        fails += 1;
    }
    // find a copyable item
    let pick = entries.iter().find(|e| e.is_item() && e.perms.contains('C')).cloned();
    match pick {
        Some(item) => {
            let cp = jv(b.call("copy", json!({"id": item.id, "dest": folder_id, "name": "test-copy"})));
            println!("3) copy '{}' → test folder: {cp}", item.name);
            let copied_id = cp.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if copied_id.is_empty() {
                fails += 1;
            } else {
                // folder contents
                let lst = jv(b.call("list", json!({"folder": folder_id})));
                let inside: Vec<Entry> = lst
                    .get("entries")
                    .and_then(|e| serde_json::from_value(e.clone()).ok())
                    .unwrap_or_default();
                println!("4) folder contents: {} entries, names: {:?}", inside.len(), inside.iter().map(|e| e.name.clone()).collect::<Vec<_>>());
                if !inside.iter().any(|e| e.id == copied_id) {
                    fails += 1;
                }
                // rename the folder
                let new_name = format!("{name}-R");
                let rn = jv(b.call("rename", json!({"id": folder_id, "name": new_name})));
                println!("5) rename folder → {new_name}: {rn}");
                let rl2 = jv(b.call("list", json!({"folder": "root"})));
                let e2: Vec<Entry> = rl2.get("entries").and_then(|e| serde_json::from_value(e.clone()).ok()).unwrap_or_default();
                let renamed = e2.iter().any(|e| e.id == folder_id && e.name == new_name);
                println!("   new name visible in root: {renamed}");
                if !renamed {
                    fails += 1;
                }
                let _ = b.call("info", json!({"id": copied_id}));
            }
        }
        None => {
            println!("3) no copyable item found (skipping)");
        }
    }

    // clean-up: delete the folder (with its contents)
    let del = jv(b.call("delete", json!({"ids": [folder_id]})));
    println!("6) delete test folder: {del}");
    let root_list2 = jv(b.call("list", json!({"folder": "root"})));
    let e3: Vec<Entry> = root_list2.get("entries").and_then(|e| serde_json::from_value(e.clone()).ok()).unwrap_or_default();
    let gone = !e3.iter().any(|e| e.id == folder_id);
    println!("7) removed from root: {gone}");
    if !gone {
        fails += 1;
    }
    b.close();
    println!("== write-test finished: {} failures ==", fails);
    if fails == 0 { 0 } else { 2 }
}
