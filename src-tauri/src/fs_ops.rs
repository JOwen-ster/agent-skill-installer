/// Filesystem operations: resolving the skills directory, copying skill files,
/// listing installed skills, and auto-renaming conflicts.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::validate::validate_skill_md;

/// Resolve the skills directory according to the selected agent.
/// Creates the directory (and all parents) if it does not exist.
pub fn resolve_skills_dir(agent: &str) -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Cannot determine home directory")?;
    let base_folder = if agent == "claude" { ".claude" } else { ".codex" };
    
    let base = if let Ok(custom_home) = std::env::var(if agent == "claude" { "CLAUDE_HOME" } else { "CODEX_HOME" }) {
        PathBuf::from(custom_home)
    } else {
        home.join(base_folder)
    };
    
    let skills_dir = base.join("skills");
    std::fs::create_dir_all(&skills_dir)
        .map_err(|e| format!("Cannot create skills directory: {}", e))?;
    Ok(skills_dir)
}

/// Windows refuses to rename or delete a folder while another process (Defender,
/// the search indexer, Explorer, an agent watching its skills dir) has a file in it
/// open, failing with os error 5 / 32 / 145. Those locks are brief, so retry.
fn is_transient_lock_error(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied
        || e.kind() == std::io::ErrorKind::DirectoryNotEmpty
        || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(145))
}

const RETRY_DELAYS_MS: [u64; 6] = [50, 100, 200, 400, 800, 1600];

fn with_retry(mut op: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut delays = RETRY_DELAYS_MS.iter();
    loop {
        match op() {
            Err(e) if is_transient_lock_error(&e) => match delays.next() {
                Some(ms) => std::thread::sleep(std::time::Duration::from_millis(*ms)),
                None => return Err(e),
            },
            other => return other,
        }
    }
}

/// `std::fs::rename`, retried while another process briefly holds a file open.
pub fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    with_retry(|| std::fs::rename(from, to))
}

/// `std::fs::remove_dir_all`, retried while another process briefly holds a file open.
/// A folder that is already gone counts as removed.
pub fn remove_dir_all_with_retry(path: &Path) -> std::io::Result<()> {
    with_retry(|| match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    })
}

/// Resolve the database directory path.
pub fn resolve_db_path() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Cannot determine home directory")?;
    Ok(home.join("agent-skill-installer.db"))
}

/// Find a unique name under `skills_dir` by appending -2, -3, etc. if needed.
/// Also enforces that the folder name uses dashes instead of spaces.
pub fn resolve_unique_name(skills_dir: &Path, desired_name: &str) -> String {
    // Replace all spaces with dashes
    let sanitized_name = desired_name.replace(' ', "-");
    
    let candidate = skills_dir.join(&sanitized_name);
    if !candidate.exists() {
        return sanitized_name;
    }
    let mut suffix = 2u32;
    loop {
        let name = format!("{}-{}", sanitized_name, suffix);
        if !skills_dir.join(&name).exists() {
            return name;
        }
        suffix += 1;
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct InstalledSkill {
    pub name: String,
    pub path: String,
    pub description: Option<String>,
    pub source_repo: Option<String>,
}

/// List all installed skills by reading the filesystem live.
/// Each subdirectory that contains a SKILL.md is a skill.
pub fn list_installed_skills(agent: &str) -> Result<Vec<InstalledSkill>, String> {
    let skills_dir = resolve_skills_dir(agent)?;
    let mut skills = Vec::new();

    let entries = std::fs::read_dir(&skills_dir)
        .map_err(|e| format!("Cannot read skills directory: {}", e))?;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let skill_md_path = path.join("SKILL.md");
            if skill_md_path.exists() {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                // Try to parse description from frontmatter
                let description = read_skill_description(&skill_md_path);
                skills.push(InstalledSkill {
                    name,
                    path: path.to_string_lossy().to_string(),
                    description,
                    source_repo: None,
                });
            }
        }
    }

    // Sort alphabetically
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(skills)
}

fn read_skill_description(skill_md_path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(skill_md_path).ok()?;
    let after_open = content.trim_start().strip_prefix("---")?;
    let after_open = after_open.trim_start_matches('\r').trim_start_matches('\n');
    let close_pos = after_open.find("\n---")
        .or_else(|| after_open.find("\r\n---"))?;
    let fm_str = &after_open[..close_pos];
    let yaml: serde_yaml::Value = serde_yaml::from_str(fm_str).ok()?;
    yaml.get("description")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct InstallFromLocalResult {
    pub skill_name: String,
    pub installed_path: String,
    pub files_written: i64,
    pub original_name: String, // name before auto-rename
}

/// Find all valid skill files recursively under `dir`.
/// A file is considered a skill file if it ends with `.md` (case-insensitive) 
/// and passes `validate_skill_md`.
pub fn find_all_skills_in(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut skills = Vec::new();

    if dir.is_file() {
        if dir.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("md")).unwrap_or(false) {
            if let Ok(content) = std::fs::read_to_string(dir) {
                if let Ok(parsed_name) = validate_skill_md(&content) {
                    skills.push((dir.to_path_buf(), parsed_name));
                }
            }
        }
        return skills;
    }

    for entry in WalkDir::new(dir).into_iter().flatten() {
        if entry.file_type().is_file() {
            let path = entry.path();
            let is_md = path.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("md"))
                .unwrap_or(false);

            // Also check for exactly "skill.md" case-insensitive, or just any .md file.
            // The prompt says "search for all 'skill.md' files", but also "if a folder has many skill files in the same directory, create skill folders for each using the title". 
            // So we'll check any .md file.
            if is_md {
                if let Ok(content) = std::fs::read_to_string(path) {
                    if let Ok(parsed_name) = validate_skill_md(&content) {
                        skills.push((path.to_path_buf(), parsed_name));
                    }
                }
            }
        }
    }
    skills
}

/// Install all skills from a local path (drag-and-drop file or folder).
/// Returns a list of installation results.
pub fn install_all_from_local_path(source_path: &Path, agent: &str) -> Result<Vec<InstallFromLocalResult>, String> {
    let skills = find_all_skills_in(source_path);
    if skills.is_empty() {
        return Err(format!("No valid skill files found in {}", source_path.display()));
    }

    let skills_dir = resolve_skills_dir(agent)?;
    let mut results = Vec::new();

    for (md_path, parsed_name) in skills {
        let is_single_file = source_path.is_file();
        let skill_root = md_path.parent().unwrap_or(source_path);

        // Always use parsed_name to ensure each skill in the same directory gets its own unique folder
        let original_name = parsed_name.clone();
        
        let final_name = resolve_unique_name(&skills_dir, &original_name);
        let dest_dir = skills_dir.join(&final_name);

        // Copy to a temp directory first, then rename atomically
        let temp_dir = skills_dir.join(format!(".tmp-{}", final_name));
        if temp_dir.exists() {
            let _ = remove_dir_all_with_retry(&temp_dir);
        }
        
        std::fs::create_dir_all(&temp_dir)
            .map_err(|e| format!("Cannot create temp dir: {}", e))?;

        let files_written;

        if is_single_file {
            files_written = match std::fs::copy(&md_path, temp_dir.join("SKILL.md")) {
                Ok(_) => 1,
                Err(e) => {
                    let _ = remove_dir_all_with_retry(&temp_dir);
                    return Err(format!("Failed to copy SKILL.md: {}", e));
                }
            };
        } else {
            files_written = match copy_dir_all(skill_root, &temp_dir) {
                Ok(c) => c,
                Err(e) => {
                    let _ = remove_dir_all_with_retry(&temp_dir);
                    return Err(e);
                }
            };

            // Ensure the specific skill file we are installing is named SKILL.md in the destination.
            // When copy_dir_all ran, it copied it exactly as it was named in skill_root.
            // Its relative path from skill_root is just its file name.
            if let Some(file_name) = md_path.file_name() {
                let dest_file_path = temp_dir.join(file_name);
                let skill_md_dest = temp_dir.join("SKILL.md");

                if dest_file_path != skill_md_dest {
                    if let Err(e) = rename_with_retry(&dest_file_path, &skill_md_dest) {
                        let _ = remove_dir_all_with_retry(&temp_dir);
                        return Err(format!("Failed to rename skill file to SKILL.md: {}", e));
                    }
                }
            }
        }

        rename_with_retry(&temp_dir, &dest_dir)
            .map_err(|e| {
                let _ = remove_dir_all_with_retry(&temp_dir);
                format!("Cannot move skill to destination: {}", e)
            })?;

        results.push(InstallFromLocalResult {
            skill_name: final_name,
            installed_path: dest_dir.to_string_lossy().to_string(),
            files_written,
            original_name,
        });
    }

    Ok(results)
}

/// Recursively copy `src` directory into `dst`, creating all necessary parent dirs.
/// Returns the number of files copied.
pub fn copy_dir_all(src: &Path, dst: &Path) -> Result<i64, String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("Cannot create destination directory: {}", e))?;

    let mut count = 0i64;
    for entry in WalkDir::new(src).min_depth(1) {
        let entry = entry.map_err(|e| format!("Walk error: {}", e))?;
        let relative = entry.path().strip_prefix(src)
            .map_err(|e| format!("Path strip error: {}", e))?;
        let target = dst.join(relative);

        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("Cannot create dir {}: {}", target.display(), e))?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create parent dir: {}", e))?;
            }
            std::fs::copy(entry.path(), &target)
                .map_err(|e| format!("Cannot copy file {}: {}", entry.path().display(), e))?;
            count += 1;
        }
    }
    Ok(count)
}

/// Delete a skill folder by its name.
pub fn delete_skill(agent: &str, skill_name: &str) -> Result<(), String> {
    let skills_dir = resolve_skills_dir(agent)?;
    let dest_dir = skills_dir.join(skill_name);
    if dest_dir.exists() {
        remove_dir_all_with_retry(&dest_dir)
            .map_err(|e| format!("Cannot delete skill folder {}: {}", skill_name, e))?;
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum CopyStatus {
    Copied,
    Skipped,
    Error,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CopySkillResult {
    pub skill_name: String,
    pub source_path: String,
    pub installed_path: String,
    pub files_written: i64,
    pub status: CopyStatus,
    pub message: Option<String>,
}

/// Copy every installed skill from one agent's skills directory to another's.
pub fn copy_all_skills(from_agent: &str, to_agent: &str) -> Result<Vec<CopySkillResult>, String> {
    if from_agent == to_agent {
        return Err("Source and destination agents must differ.".to_string());
    }
    let src = resolve_skills_dir(from_agent)?;
    let dst = resolve_skills_dir(to_agent)?;
    copy_all_skills_between_dirs(&src, &dst)
}

/// Copy each skill folder (a direct subdirectory containing SKILL.md) from `src` into `dst`.
/// Hidden folders (e.g. Codex's `.system`) are ignored. Skills whose folder name already
/// exists in `dst` are skipped rather than renamed, so repeated copies stay idempotent.
pub fn copy_all_skills_between_dirs(src: &Path, dst: &Path) -> Result<Vec<CopySkillResult>, String> {
    let same_dir = match (src.canonicalize(), dst.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => src == dst,
    };
    if same_dir {
        return Err("Both agents use the same skills directory; nothing to copy.".to_string());
    }
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("Cannot create skills directory: {}", e))?;

    let entries = std::fs::read_dir(src)
        .map_err(|e| format!("Cannot read skills directory: {}", e))?;

    let mut skill_dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join("SKILL.md").is_file())
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_string();
            (!name.starts_with('.')).then_some((name, path))
        })
        .collect();
    skill_dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut results = Vec::new();
    for (name, path) in skill_dirs {
        let dest_dir = dst.join(&name);
        let mut result = CopySkillResult {
            skill_name: name.clone(),
            source_path: path.to_string_lossy().to_string(),
            installed_path: dest_dir.to_string_lossy().to_string(),
            files_written: 0,
            status: CopyStatus::Copied,
            message: None,
        };

        if dest_dir.exists() {
            result.status = CopyStatus::Skipped;
            result.message = Some("A skill with this name is already installed.".to_string());
            results.push(result);
            continue;
        }

        let temp_dir = dst.join(format!(".tmp-{}", name));
        if temp_dir.exists() {
            let _ = remove_dir_all_with_retry(&temp_dir);
        }
        let outcome = copy_dir_all(&path, &temp_dir).and_then(|count| {
            rename_with_retry(&temp_dir, &dest_dir)
                .map(|_| count)
                .map_err(|e| format!("Cannot move skill to destination: {}", e))
        });
        match outcome {
            Ok(count) => result.files_written = count,
            Err(e) => {
                let _ = remove_dir_all_with_retry(&temp_dir);
                result.status = CopyStatus::Error;
                result.message = Some(e);
            }
        }
        results.push(result);
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("asi-test-{}-{}-{}", tag, std::process::id(), nanos));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn copies_new_skills_and_skips_existing_ones() {
        let root = temp_root("copy");
        let (src, dst) = (root.join("codex"), root.join("claude"));
        write(&src.join("pdf/SKILL.md"), "---\nname: pdf\n---\n");
        write(&src.join("pdf/scripts/run.py"), "print(1)");
        write(&src.join("docx/SKILL.md"), "source");
        write(&src.join(".system/skill-installer/SKILL.md"), "hidden");
        write(&src.join("not-a-skill/README.md"), "nope");
        write(&dst.join("docx/SKILL.md"), "existing");

        let results = copy_all_skills_between_dirs(&src, &dst).unwrap();
        let summary: Vec<_> = results.iter().map(|r| (r.skill_name.as_str(), r.status.clone())).collect();
        assert_eq!(summary, vec![("docx", CopyStatus::Skipped), ("pdf", CopyStatus::Copied)]);
        assert_eq!(results[1].files_written, 2);
        assert!(dst.join("pdf/scripts/run.py").is_file());
        assert_eq!(std::fs::read_to_string(dst.join("docx/SKILL.md")).unwrap(), "existing");
        assert!(!dst.join(".system").exists());
        assert!(!dst.join("not-a-skill").exists());

        // Re-running is a no-op.
        let again = copy_all_skills_between_dirs(&src, &dst).unwrap();
        assert!(again.iter().all(|r| r.status == CopyStatus::Skipped));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn rename_and_delete_wait_out_a_briefly_locked_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp_root("lock");
        let (from, to) = (root.join(".tmp-pdf"), root.join("pdf"));
        write(&from.join("SKILL.md"), "x");

        // Open with no sharing, like a scanner would, and release it shortly after.
        let lock = |path: PathBuf| {
            let file = std::fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(150));
                drop(file);
            })
        };

        let held = lock(from.join("SKILL.md"));
        assert_eq!(std::fs::rename(&from, &to).unwrap_err().raw_os_error(), Some(5));
        rename_with_retry(&from, &to).unwrap();
        held.join().unwrap();
        assert!(to.join("SKILL.md").is_file());

        let held = lock(to.join("SKILL.md"));
        remove_dir_all_with_retry(&to).unwrap();
        held.join().unwrap();
        assert!(!to.exists());

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_to_copy_into_the_same_directory() {
        let root = temp_root("same");
        assert!(copy_all_skills_between_dirs(&root, &root).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
