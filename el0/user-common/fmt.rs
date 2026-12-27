// No-alloc text helpers shared by the EL0 programs.

pub fn text_of(buf: &[u8], n: i64) -> &str {
    if n <= 0 {
        return "";
    }
    let n = n as usize;
    let n = if n < buf.len() { n } else { buf.len() };
    core::str::from_utf8(&buf[..n]).unwrap_or("")
}

pub fn write_dec(buf: &mut [u8], mut value: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    if value == 0 {
        if buf.is_empty() {
            return 0;
        }
        buf[0] = b'0';
        return 1;
    }
    while value > 0 {
        i -= 1;
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    let digits = &tmp[i..];
    let n = digits.len().min(buf.len());
    buf[..n].copy_from_slice(&digits[..n]);
    n
}

pub fn push_bytes(buf: &mut [u8], n: &mut usize, bytes: &[u8]) {
    for &byte in bytes {
        if *n >= buf.len() {
            return;
        }
        buf[*n] = byte;
        *n += 1;
    }
}

pub fn push_dec(buf: &mut [u8], n: &mut usize, value: u64) {
    let mut tmp = [0u8; 20];
    let len = write_dec(&mut tmp, value);
    push_bytes(buf, n, &tmp[..len]);
}

pub fn push_ip(buf: &mut [u8], n: &mut usize, ip: [u8; 4]) {
    let mut i = 0;
    while i < 4 {
        if i > 0 {
            push_bytes(buf, n, b".");
        }
        push_dec(buf, n, ip[i] as u64);
        i += 1;
    }
}

pub fn write_ip(out: &mut [u8], ip: [u8; 4]) -> usize {
    let mut n = 0;
    push_ip(out, &mut n, ip);
    n
}
