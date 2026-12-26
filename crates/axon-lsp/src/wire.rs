use serde_json::Value;
use std::io::{self, BufRead, Read, Write};

const LIMIT: usize = 2 * 1024 * 1024;
pub(crate) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid LSP message")
}

pub(crate) fn read(input: &mut impl BufRead) -> io::Result<Value> {
    let mut header = (&mut *input).take(8192);
    let mut length = None;
    loop {
        let mut line = String::new();
        header.read_line(&mut line)?;
        let line = line.strip_suffix("\r\n").ok_or_else(invalid)?;
        if line.is_empty() {
            break;
        }
        let (key, value) = line.split_once(':').ok_or_else(invalid)?;
        if key.eq_ignore_ascii_case("Content-Length") {
            let value = value.trim();
            if length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            length = Some(value.parse::<usize>().map_err(|_| invalid())?);
        }
    }
    let mut body = vec![0; length.filter(|n| *n <= LIMIT).ok_or_else(invalid)?];
    input.read_exact(&mut body)?;
    let msg: Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
    if msg["jsonrpc"] != "2.0" {
        return Err(invalid());
    }
    Ok(msg)
}

pub(crate) fn encode(msg: &Value) -> io::Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > LIMIT {
        return Err(invalid());
    }
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.write_all(&body)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framed_bytes_and_limits() {
        let value = serde_json::json!({"jsonrpc":"2.0","result":"🦀"});
        let bytes = encode(&value).unwrap();
        let mut input = bytes.as_slice();
        assert_eq!(read(&mut input).unwrap(), value);
        assert!(input.is_empty());
        for bad in [
            "Content-Length: 2097153\r\n\r\n",
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\n0",
            "Content-Length: 4\r\n\r\n{}",
            "Content-Length: -1\r\n\r\n",
            "Content-Length: 1\r\n\r\n{",
            "Content-Length: 2\r\n\r\n{}",
            &"a".repeat(8193),
        ] {
            assert!(read(&mut bad.as_bytes()).is_err());
        }
    }
}
