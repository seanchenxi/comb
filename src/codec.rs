use anyhow::{Result, bail};

pub trait Codec {
    fn encode(&self, plain: &[u8]) -> Result<Vec<u8>>;
    fn decode(&self, stored: &[u8]) -> Result<Vec<u8>>;
    fn extension(&self) -> &'static str;
}

pub struct Plain;

impl Codec for Plain {
    fn encode(&self, plain: &[u8]) -> Result<Vec<u8>> {
        Ok(plain.to_vec())
    }
    fn decode(&self, stored: &[u8]) -> Result<Vec<u8>> {
        Ok(stored.to_vec())
    }
    fn extension(&self) -> &'static str {
        "md"
    }
}

pub fn codec_for(encryption: &str) -> Result<Box<dyn Codec>> {
    match encryption {
        "none" => Ok(Box::new(Plain)),
        other => bail!("encryption '{other}' arrive en phase 2"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_codec_is_identity() {
        let c = codec_for("none").unwrap();
        assert_eq!(c.extension(), "md");
        assert_eq!(c.encode(b"abc").unwrap(), b"abc");
        assert_eq!(c.decode(b"abc").unwrap(), b"abc");
    }

    #[test]
    fn age_codec_is_phase2_error() {
        let err = codec_for("age").err().unwrap().to_string();
        assert!(err.contains("encryption 'age' arrive en phase 2"), "{err}");
    }
}
