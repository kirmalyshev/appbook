use std::fs;
use std::path::Path;

pub fn link_skill(home: &Path, skill_dir: &Path) -> Result<String, String> {
    let link = home.join(".claude/skills/appbook");
    if let Ok(meta) = fs::symlink_metadata(&link) {
        if meta.file_type().is_symlink() && fs::read_link(&link).ok().as_deref() == Some(skill_dir)
        {
            return Ok(format!(
                "{} is already linked to {}",
                link.display(),
                skill_dir.display()
            ));
        }
        return Err(format!(
            "{} exists and was not created by appbook; remove it and run appbook skill again",
            link.display()
        ));
    }
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(skill_dir, &link).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(skill_dir, &link).map_err(|e| e.to_string())?;
    Ok(format!(
        "linked {} -> {}",
        link.display(),
        skill_dir.display()
    ))
}

pub fn materialize_skill() -> Result<std::path::PathBuf, String> {
    let dir = dirs::cache_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("appbook")
        .join("skill");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, body) in [
        ("SKILL.md", include_str!("../skill/SKILL.md")),
        ("README.md", include_str!("../skill/README.md")),
        ("AGENTS.md", include_str!("../skill/AGENTS.md")),
    ] {
        let file = dir.join(name);
        if fs::read_to_string(&file).ok().as_deref() != Some(body) {
            let tmp = dir.join(format!(".{name}.tmp"));
            fs::write(&tmp, body).map_err(|e| format!("{}: {e}", file.display()))?;
            fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))?;
        }
    }
    Ok(dir)
}
