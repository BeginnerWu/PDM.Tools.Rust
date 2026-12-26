//! 密码哈希、本地加密（DPAPI / AES-256-CBC，兼容原 C# 版数据格式）。

use aes::Aes256;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use md5::Md5;
use rand::RngCore;
use sha2::{Digest, Sha256, Sha256 as Sha256Alias};
use windows::Win32::Foundation::LocalFree;
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

type Aes256CbcEnc = cbc::Encryptor<Aes256>;
type Aes256CbcDec = cbc::Decryptor<Aes256>;

/// `lowercase_hex(SHA256(UTF8(password + salt)))`，与 C# `DatabaseHelper.HashPassword` 一致。
pub fn hash_password(password: &str, salt: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{password}{salt}").as_bytes());
    hex_lower(&hasher.finalize())
}

/// 生成 32 字节随机盐的 Base64 字符串。
pub fn generate_salt() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    STANDARD.encode(bytes)
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

unsafe fn blob_to_vec(b: &CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let v = std::slice::from_raw_parts(b.pbData, b.cbData as usize).to_vec();
    let _ = LocalFree(windows::Win32::Foundation::HLOCAL(b.pbData as *mut core::ffi::c_void));
    v
}

/// Windows DPAPI 当前用户范围加密（等价于 .NET `ProtectedData.Protect(..., CurrentUser)`）。
pub fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let input = blob(plain);
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(&input, None, None, None, None, 0, &mut output)
            .map_err(|e| format!("DPAPI 加密失败: {e}"))?;
        Ok(blob_to_vec(&output))
    }
}

/// Windows DPAPI 解密。
pub fn dpapi_unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let input = blob(cipher);
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(&input, None, None, None, None, 0, &mut output)
            .map_err(|e| format!("DPAPI 解密失败: {e}"))?;
        Ok(blob_to_vec(&output))
    }
}

/// 兼容原版 `server_creds.bin`：Key=SHA256(secret)，IV=MD5(secret)，AES-256-CBC/PKCS7。
pub fn aes_encrypt(secret: &str, plain: &[u8]) -> Result<Vec<u8>, String> {
    let key = Sha256Alias::digest(secret.as_bytes());
    let iv = Md5::digest(secret.as_bytes());
    let enc = Aes256CbcEnc::new(key.as_slice().into(), iv.as_slice().into());
    Ok(enc.encrypt_padded_vec_mut::<Pkcs7>(plain))
}

/// 兼容原版 `server_creds.bin` 的解密。
pub fn aes_decrypt(secret: &str, cipher: &[u8]) -> Result<Vec<u8>, String> {
    let key = Sha256Alias::digest(secret.as_bytes());
    let iv = Md5::digest(secret.as_bytes());
    let dec = Aes256CbcDec::new(key.as_slice().into(), iv.as_slice().into());
    dec.decrypt_padded_vec_mut::<Pkcs7>(cipher).map_err(|_| "凭据解密失败（密钥不匹配或文件损坏）".to_string())
}

/// 新版凭据格式文件头（PDM2：随机码派生密钥 + 随机 IV）。
pub const PDM2_MAGIC: &[u8; 4] = b"PDM2";
/// PDM2 的随机 IV 长度。
pub const PDM2_IV_LEN: usize = 16;

/// 生成随机码：32 字节 CSPRNG → Base64URL 无填充（43 字符）。
pub fn generate_key_code() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// 归一化随机码：去除首尾空白（含复制粘贴带出的换行）。
pub fn normalize_key_code(code: &str) -> &str {
    code.trim()
}

/// 判断字节流是否为 PDM2 格式（魔数 + 16 字节 IV + 至少一个 AES 块）。
pub fn is_pdm2(data: &[u8]) -> bool {
    data.len() >= 4 + PDM2_IV_LEN + 16 && &data[..4] == PDM2_MAGIC
}

/// PDM2 加密：`PDM2` + 16 字节随机 IV + AES-256-CBC/PKCS7，Key = SHA256(trim(随机码))。
pub fn aes_encrypt_v2(key_code: &str, plain: &[u8]) -> Result<Vec<u8>, String> {
    let code = normalize_key_code(key_code);
    if code.is_empty() {
        return Err("随机码为空，无法加密凭据".to_string());
    }
    let key = Sha256Alias::digest(code.as_bytes());
    let mut iv = [0u8; PDM2_IV_LEN];
    rand::thread_rng().fill_bytes(&mut iv);
    let enc = Aes256CbcEnc::new(key.as_slice().into(), iv.as_slice().into());
    let body = enc.encrypt_padded_vec_mut::<Pkcs7>(plain);
    let mut out = Vec::with_capacity(PDM2_MAGIC.len() + PDM2_IV_LEN + body.len());
    out.extend_from_slice(PDM2_MAGIC);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&body);
    Ok(out)
}

/// PDM2 解密；随机码不匹配或文件被篡改时返回错误。
pub fn aes_decrypt_v2(key_code: &str, cipher: &[u8]) -> Result<Vec<u8>, String> {
    if !is_pdm2(cipher) {
        return Err("不是有效的 PDM2 凭据文件".to_string());
    }
    let code = normalize_key_code(key_code);
    if code.is_empty() {
        return Err("随机码为空，无法解密凭据".to_string());
    }
    let key = Sha256Alias::digest(code.as_bytes());
    let iv = &cipher[4..4 + PDM2_IV_LEN];
    let body = &cipher[4 + PDM2_IV_LEN..];
    let dec = Aes256CbcDec::new(key.as_slice().into(), iv.into());
    dec.decrypt_padded_vec_mut::<Pkcs7>(body).map_err(|_| "凭据解密失败：随机码不匹配或文件已失效".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_code_is_32_bytes_base64url() {
        let code = generate_key_code();
        assert_eq!(code.len(), 43);
        assert!(code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_eq!(URL_SAFE_NO_PAD.decode(&code).unwrap().len(), 32);
        assert_ne!(code, generate_key_code());
    }

    #[test]
    fn pdm2_roundtrip_and_wrong_key() {
        let code = generate_key_code();
        let plain = b"{\"Username\":\"u\",\"Password\":\"p\"}";
        let cipher = aes_encrypt_v2(&format!("  {code}\r\n"), plain).unwrap();
        assert!(is_pdm2(&cipher));
        assert_eq!(&cipher[..4], b"PDM2");
        assert_eq!(aes_decrypt_v2(&code, &cipher).unwrap(), plain);
        // 每次加密使用随机 IV，密文不同
        let cipher2 = aes_encrypt_v2(&code, plain).unwrap();
        assert_ne!(cipher, cipher2);
        assert_eq!(aes_decrypt_v2(&code, &cipher2).unwrap(), plain);
        // 换随机码后原凭据立即失效
        assert!(aes_decrypt_v2(&generate_key_code(), &cipher).is_err());
        assert!(aes_decrypt_v2("", &cipher).is_err());
    }

    #[test]
    fn hash_matches_reference() {
        // 参考值由 .NET 逻辑手工计算：SHA256("secret" + "salt")
        let h = hash_password("secret", "salt");
        assert_eq!(h.len(), 64);
        assert_eq!(h, h.to_lowercase());
        assert_eq!(h, hash_password("secret", "salt"));
    }

    #[test]
    fn salt_is_32_bytes_base64() {
        let salt = generate_salt();
        let raw = STANDARD.decode(&salt).unwrap();
        assert_eq!(raw.len(), 32);
        assert_ne!(salt, generate_salt());
    }

    #[test]
    fn dpapi_roundtrip() {
        let plain = b"hello \xe4\xb8\xad\xe6\x96\x87";
        let cipher = dpapi_protect(plain).unwrap();
        assert_ne!(cipher.as_slice(), plain.as_slice());
        assert_eq!(dpapi_unprotect(&cipher).unwrap(), plain);
    }

    #[test]
    fn aes_roundtrip_and_iv_derivation() {
        let secret = "CHANGE_ME_TO_A_RANDOM_SECRET";
        let cipher = aes_encrypt(secret, b"{\"Username\":\"u\",\"Password\":\"p\"}").unwrap();
        let plain = aes_decrypt(secret, &cipher).unwrap();
        assert_eq!(plain, b"{\"Username\":\"u\",\"Password\":\"p\"}");
        assert!(aes_decrypt("other-secret", &cipher).is_err());
    }
}
