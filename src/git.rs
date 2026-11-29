use chrono::{TimeZone, Utc};
use std::{fs, path::Path};

// No repository (a server folder without .git) returns null, as the fork's 3.x did: the game stores these
// results as the round's commit hash and date, so an error text must not stand in for a revision.
byond_fn!(fn rg_git_revparse(rev) {
    revparse(Path::new("."), rev)
});

byond_fn!(fn rg_git_commit_date(rev, format) {
    commit_date(Path::new("."), rev, format)
});

byond_fn!(fn rg_git_commit_date_head(format) {
    let head_log_path = Path::new(".git").join("logs").join("HEAD");
    let head_log = fs::metadata(&head_log_path).ok()?;
    if !head_log.is_file() {
        return None;
    }
    head_log_date(&fs::read_to_string(&head_log_path).ok()?, format)
});

fn revparse(dir: &Path, rev: &str) -> Option<String> {
    let repository = gix::open(dir).ok()?;
    repository
        .rev_parse_single(rev)
        .ok()
        .map(|object| object.to_string())
}

fn commit_date(dir: &Path, rev: &str, format: &str) -> Option<String> {
    let repository = gix::open(dir).ok()?;
    let rev = repository.rev_parse_single(rev).ok()?;
    let object = rev.object().ok()?;
    let commit = object.try_into_commit().ok()?;
    let commit_time = commit.committer().ok()?.time().ok()?.seconds;
    let datetime = Utc.timestamp_opt(commit_time, 0).latest()?;
    Some(datetime.format(format).to_string())
}

/// The date of the last entry of a reflog (`.git/logs/HEAD`), which ends with a newline.
fn head_log_date(log: &str, format: &str) -> Option<String> {
    let last_entry = log
        .lines()
        .last()?
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    if last_entry.len() < 5 {
        // 5 is the timestamp
        return None;
    }
    let datetime = Utc.timestamp_opt(last_entry[4].parse().ok()?, 0).latest()?;
    Some(datetime.format(format).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_repository_gives_null() {
        let dir = std::env::temp_dir().join(format!("rustg-git-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(revparse(&dir, "HEAD"), None);
        assert_eq!(commit_date(&dir, "HEAD", "%F"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn head_log_date_reads_last_entry() {
        let log =
            "0000 1111 A <a@b> 1600000000 +0000\tclone\n1111 2222 A <a@b> 1700000000 +0000\tpull\n";
        assert_eq!(head_log_date(log, "%F").as_deref(), Some("2023-11-14"));
        assert_eq!(head_log_date("", "%F"), None);
    }
}
