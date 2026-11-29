use crate::error::Result;
use base64::{Engine, prelude::BASE64_STANDARD};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Read, Write},
};

byond_fn!(fn file_read(path) {
    read(path).ok()
});

byond_fn!(fn file_exists(path) {
    Some(exists(path))
});

byond_fn!(fn file_write(data, path, ...rest) {
    write(data, path, decode_requested(rest)).err()
});

byond_fn!(fn file_append(data, path) {
    append(data, path).err()
});

byond_fn!(fn file_get_line_count(path) {
    Some(get_line_count(path).ok()?.to_string())
});

byond_fn!(fn file_seek_line(path, line) {
    seek_line(path, match line.parse::<usize>() {
        Ok(line) => line,
        Err(_) => return None,
    })
});

/// The third argument of rustg_file_write: only the text "true" asks for base64 decoding.
fn decode_requested(rest: &[std::borrow::Cow<str>]) -> bool {
    rest.first().map(|x| &**x) == Some("true")
}

fn read(path: &str) -> Result<String> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    let mut file = BufReader::new(file);

    let mut content = String::with_capacity(metadata.len() as usize);
    file.read_to_string(&mut content)?;
    let content = content.replace('\r', "");

    Ok(content)
}

fn exists(path: &str) -> String {
    let path = std::path::Path::new(path);
    path.exists().to_string()
}

fn write(data: &str, path: &str, base64decode: bool) -> Result<usize> {
    // decode before touching the filesystem, so bad input leaves neither a tmp file nor a changed target
    let decoded;
    let bytes = if base64decode {
        decoded = BASE64_STANDARD
            .decode(data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        decoded.as_slice()
    } else {
        data.as_bytes()
    };

    let path: &std::path::Path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // basically, this is just like, in case the filesystem has an issue, we won't nuke the original file if there is one
    // write to tmp file first - then rename it to original filename if everything succeeds
    let tmp_path = path.with_extension("tmp");
    let mut file = File::create(&tmp_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;

    std::fs::rename(&tmp_path, path)?;
    Ok(bytes.len())
}

fn append(data: &str, path: &str) -> Result<usize> {
    let path: &std::path::Path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut file = BufWriter::new(OpenOptions::new().append(true).create(true).open(path)?);
    let written = file.write(data.as_bytes())?;

    file.flush()?;
    file.into_inner()
        .map_err(|e| std::io::Error::new(e.error().kind(), e.error().to_string()))?
        .sync_all()?;

    Ok(written)
}

fn get_line_count(path: &str) -> Result<u32> {
    let file = BufReader::new(File::open(path)?);
    Ok(file.lines().count() as u32)
}

fn seek_line(path: &str, line: usize) -> Option<String> {
    let file = BufReader::new(File::open(path).ok()?);
    file.lines().nth(line).and_then(std::result::Result::ok)
}

#[cfg(test)]
mod tests {
    use super::{decode_requested, write};

    #[test]
    fn decode_only_on_true() {
        assert!(decode_requested(&["true".into()]));
        assert!(!decode_requested(&[]));
        assert!(!decode_requested(&["TRUE".into()]));
        assert!(!decode_requested(&["1".into()]));
    }

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rustg-file-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_plain_keeps_text() {
        let dir = scratch_dir("plain");
        let target = dir.join("out.ogg");
        write("T2dnUw==", target.to_str().unwrap(), false).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"T2dnUw==");
        assert!(!dir.join("out.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_base64_decodes() {
        let dir = scratch_dir("b64");
        let target = dir.join("out.ogg");
        write("T2dnUw==", target.to_str().unwrap(), true).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"OggS");
        assert!(!dir.join("out.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_bad_base64_keeps_old_file() {
        let dir = scratch_dir("bad");
        let target = dir.join("out.ogg");
        std::fs::write(&target, b"old").unwrap();
        assert!(write("not base64!", target.to_str().unwrap(), true).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert!(!dir.join("out.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
