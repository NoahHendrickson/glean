//! Bit-level reader over an RBSP (emulation-prevention bytes removed).

use anyhow::{Result, bail};

/// Remove H.264/HEVC emulation prevention bytes (0x000003 -> 0x0000).
pub fn nal_to_rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0usize;
    for &b in nal {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
        out.push(b);
    }
    out
}

pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn bit(&mut self) -> Result<u32> {
        let byte = self.pos / 8;
        if byte >= self.data.len() {
            bail!("bitstream truncated");
        }
        let v = (self.data[byte] >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Ok(v as u32)
    }

    pub fn bits(&mut self, n: u32) -> Result<u64> {
        debug_assert!(n <= 64);
        let mut v = 0u64;
        for _ in 0..n {
            v = (v << 1) | self.bit()? as u64;
        }
        Ok(v)
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        if (self.pos + n).div_ceil(8) > self.data.len() {
            bail!("bitstream truncated");
        }
        self.pos += n;
        Ok(())
    }

    /// Unsigned Exp-Golomb.
    pub fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                bail!("bad exp-golomb code");
            }
        }
        if zeros == 0 {
            return Ok(0);
        }
        let rest = self.bits(zeros)? as u32;
        Ok((1u32 << zeros) - 1 + rest)
    }

    /// Signed Exp-Golomb: 1, 2, 3, 4 read as 1, -1, 2, -2.
    pub fn se(&mut self) -> Result<i32> {
        let k = i64::from(self.ue()?);
        Ok(if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) } as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_emulation_prevention() {
        assert_eq!(nal_to_rbsp(&[0, 0, 3, 1, 0, 0, 3, 0]), vec![0, 0, 1, 0, 0, 0]);
        assert_eq!(nal_to_rbsp(&[0, 3, 0, 0, 3]), vec![0, 3, 0, 0]);
    }

    #[test]
    fn reads_exp_golomb() {
        // 1 | 010 | 011 | 00100 | 00101 -> 0, 1, 2, 3, 4
        let data = [0b1010_0110, 0b0100_0010, 0b1000_0000];
        let mut r = BitReader::new(&data);
        for want in 0..5 {
            assert_eq!(r.ue().unwrap(), want);
        }
        let mut r = BitReader::new(&data);
        for want in [0, 1, -1, 2, -2] {
            assert_eq!(r.se().unwrap(), want);
        }
    }
}
