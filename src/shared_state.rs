//! 備份服務和網站共用的小檔案，放在資料庫以外，因為還原和重設會換掉資料庫。對應 backups/state.py。

use std::{fs, io::Write, os::unix::fs::PermissionsExt};

use serde_json::Value;

use crate::App;

/// 還原或重設進行中才有這個檔案。
pub const MAINTENANCE: &str = "maintenance.json";
/// 最近一次還原或重設的結果。
pub const LAST_OPERATION: &str = "last-operation.json";

pub fn read(app: &App, name: &str) -> Option<Value> {
    let raw = fs::read(app.config.state.join(name)).ok()?;
    serde_json::from_slice(&raw).ok().filter(Value::is_object)
}

/// 一次換掉整個檔案，讀的人不會看到寫到一半的內容。
pub fn write(app: &App, name: &str, value: &Value) -> std::io::Result<()> {
    let folder = &app.config.state;
    fs::create_dir_all(folder)?;
    let mut file = tempfile::Builder::new().prefix(&format!(".{name}.")).tempfile_in(folder)?;
    file.write_all(value.to_string().as_bytes())?;
    file.as_file().set_permissions(fs::Permissions::from_mode(0o640))?;
    file.persist(folder.join(name))?;
    Ok(())
}

pub fn remove(app: &App, name: &str) -> std::io::Result<()> {
    match fs::remove_file(app.config.state.join(name)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
