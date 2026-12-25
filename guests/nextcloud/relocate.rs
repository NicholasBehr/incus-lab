// The Node payload uses absolute offsets. Replace exactly one interpreter
// string per executable without shifting any bytes.
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};

const OLD: &[u8; 28] = b"/lib64/ld-linux-x86-64.so.2\0";
const NEW: &[u8; 28] = b"/run/nextcloud-office/ld.so\0";

fn offset(data: &[u8]) -> io::Result<u64> {
    let mut matches = data
        .windows(OLD.len())
        .enumerate()
        .filter(|(_, w)| *w == OLD);
    match (matches.next(), matches.next()) {
        (Some((position, _)), None) => Ok(position as u64),
        _ => Err(io::Error::other("expected exactly one interpreter")),
    }
}

fn main() -> io::Result<()> {
    for path in [
        "server/DocService/docservice",
        "server/FileConverter/converter",
    ] {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        file.seek(SeekFrom::Start(offset(&bytes)?))?;
        file.write_all(NEW)?;
    }
    Ok(())
}

#[test]
fn rejects_missing_or_duplicate_interpreter() {
    assert!(offset(b"").is_err());
    assert!(offset(&OLD.repeat(2)).is_err());
    assert_eq!(
        offset(&[b"prefix".as_slice(), OLD, b"suffix"].concat()).unwrap(),
        6
    );
}
