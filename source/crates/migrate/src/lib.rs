//! Old /storage/wsui JSON -> store (profile 1). Typed tables per store::SPECS, everything else lands whole in `raw`.
use anyhow::Result;
use rusqlite::{types::Value as Sql, Transaction};
use serde_json::{Map, Value};
use std::{fs, path::Path};

const PROFILE: i64 = 1;
/// Not migrated: secrets, media, backups, locks, temp files.
const SKIP_DIRS: &[&str] = &["private", "youtube-auth-backup", "icons", "wallpapers"];
const DIRS: &[&str] = &["episodes", "searchcache"];

#[derive(Default)]
pub struct Stat { pub file: String, pub items: usize, pub rows: usize, pub raw: usize }

fn sql(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(*b as i64),
        Value::Number(n) => n.as_i64().map(Sql::Integer).unwrap_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => Sql::Text(s.clone()),
        o => Sql::Text(o.to_string()),
    }
}

fn raw(tx: &Transaction, file: &str, key: &str, v: &Value) -> Result<()> {
    tx.execute("INSERT INTO raw VALUES (?,?,?,?)", rusqlite::params![PROFILE, file, key, v.to_string()])?;
    Ok(())
}

fn typed(tx: &Transaction, s: &store::Spec, items: Vec<(Option<&str>, &Value)>, st: &mut Stat) -> Result<()> {
    let cols: String = s.scalars.iter().map(|c| format!("\"{c}\",")).collect();
    let q = vec!["?"; s.scalars.len() + 4].join(",");
    let insert = format!("INSERT INTO {}(profile_id, ord, k, {cols} meta) VALUES ({q})", s.table);
    for (ord, (k, v)) in items.into_iter().enumerate() {
        let mut obj = match v { Value::Object(m) => m.clone(), o => Map::from_iter([("v".to_string(), o.clone())]) };
        let key = match (k, s.list_key) {
            (Some(k), _) => k.to_string(),
            (None, Some(f)) => match obj.get(f) {
                Some(Value::String(x)) if f == "title" => store::norm(x),
                Some(Value::String(x)) => x.clone(),
                Some(x) => x.to_string(),
                None => String::new(),
            },
            _ => String::new(),
        };
        let mut p = vec![Sql::Integer(PROFILE), Sql::Integer(ord as i64), Sql::Text(key)];
        p.extend(s.scalars.iter().map(|c| obj.remove(*c).map_or(Sql::Null, |v| sql(&v))));
        let meta: Map<_, _> = s.nested.iter().filter_map(|c| obj.remove(*c).map(|v| (c.to_string(), v))).collect();
        p.push(if meta.is_empty() { Sql::Null } else { Sql::Text(Value::Object(meta).to_string()) });
        tx.execute(&insert, rusqlite::params_from_iter(p))?;
        st.rows += 1;
        if let Some(f) = s.list_key { obj.remove(f); }
        if !obj.is_empty() {
            raw(tx, &format!("{}#extra", s.file), &ord.to_string(), &Value::Object(obj))?;
            st.raw += 1;
        }
    }
    Ok(())
}

fn generic(tx: &Transaction, file: &str, v: &Value, st: &mut Stat) -> Result<()> {
    let items: Vec<(String, &Value)> = match v {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
        o => vec![(String::new(), o)],
    };
    for (k, v) in items { raw(tx, file, &k, v)?; st.items += 1; st.raw += 1; }
    Ok(())
}

/// Plain-JSON files parse as JSON; anything else (anime-audio.txt, .jikan-down) is kept as a string.
fn read(p: &Path) -> Result<Value> {
    let t = fs::read_to_string(p)?;
    Ok(serde_json::from_str(&t).unwrap_or(Value::String(t)))
}

pub fn run(dir: &Path, db: &Path) -> Result<Vec<Stat>> {
    let _ = fs::remove_file(db);
    let mut conn = store::open(db)?;
    let tx = conn.transaction()?;
    let mut stats = vec![];
    let mut names: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    names.sort_by_key(|e| e.file_name());
    for e in names {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        // sign-in device codes and requests are login material: they stay out of the DB (REQUIREMENTS: Security)
        let skip = name.starts_with("signin-") || name.starts_with('.') || name.contains(".bak") || name.ends_with(".png") || SKIP_DIRS.contains(&name.as_str());
        if skip { continue; }
        let mut st = Stat { file: name.clone(), ..Default::default() };
        if path.is_dir() {
            if !DIRS.contains(&name.as_str()) { continue; }
            for f in fs::read_dir(&path)? {
                let f = f?;
                raw(&tx, &name, &f.file_name().to_string_lossy(), &read(&f.path())?)?;
                st.items += 1; st.raw += 1;
            }
        } else {
            let v = read(&path)?;
            let spec = store::SPECS.iter().find(|s| s.file == name);
            match (spec, &v) {
                (Some(s), Value::Object(m)) if s.list_key.is_none() => {
                    st.items = m.len();
                    typed(&tx, s, m.iter().map(|(k, v)| (Some(k.as_str()), v)).collect(), &mut st)?;
                }
                (Some(s), Value::Array(a)) if s.list_key.is_some() => {
                    st.items = a.len();
                    typed(&tx, s, a.iter().map(|v| (None, v)).collect(), &mut st)?;
                }
                _ => generic(&tx, &name, &v, &mut st)?,
            }
        }
        stats.push(st);
    }
    tx.commit()?;
    Ok(stats)
}
