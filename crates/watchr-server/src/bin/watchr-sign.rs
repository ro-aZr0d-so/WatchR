//! Ed25519 release signing helper for WatchR client auto-updates.
//!
//! Signs the lowercase hex SHA-256 string of an artifact, matching the
//! verification in `watchr-rust/src/platform/updater.rs`.

use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use sha2::{Digest, Sha256};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("watchr-sign: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((cmd, rest)) = args.split_first() else {
        return Err(usage());
    };
    match cmd.as_str() {
        "keygen" => {
            let (pkcs8_b64, pubkey_b64) = generate_keypair_b64()?;
            println!("WATCHR_SIGNING_KEY={pkcs8_b64}");
            println!("WATCHR_UPDATE_PUBKEY={pubkey_b64}");
            Ok(())
        }
        "sign" => {
            let (key_file, artifact) = parse_sign_args(rest)?;
            let pkcs8_b64 = read_signing_key(key_file.as_deref())?;
            let (sha256_hex, sig_b64) = sign_artifact(&pkcs8_b64, &artifact)?;
            let sig_path = sidecar_sig_path(&artifact);
            fs::write(&sig_path, format!("{sig_b64}\n"))
                .map_err(|e| format!("cannot write {}: {e}", sig_path.display()))?;
            println!("sha256={sha256_hex}");
            println!("sig={}", sig_path.display());
            Ok(())
        }
        "verify" => {
            if rest.len() < 2 || rest.len() > 3 {
                return Err(usage());
            }
            let pubkey_b64 = &rest[0];
            let artifact = Path::new(&rest[1]);
            let sig_path = rest
                .get(2)
                .map(PathBuf::from)
                .unwrap_or_else(|| sidecar_sig_path(artifact));
            let sig_b64 = fs::read_to_string(&sig_path)
                .map_err(|e| format!("cannot read {}: {e}", sig_path.display()))?;
            let sha256_hex = verify_artifact(pubkey_b64, artifact, &sig_b64)?;
            println!("OK ({sha256_hex})");
            Ok(())
        }
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage:\n  watchr-sign keygen\n  watchr-sign sign [--key-file <path>] <artifact>\n  watchr-sign verify <pubkey_b64> <artifact> [<sig_path>]".into()
}

fn parse_sign_args(args: &[String]) -> Result<(Option<PathBuf>, PathBuf), String> {
    let mut key_file = None;
    let mut artifact = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--key-file" {
            let Some(val) = args.get(i + 1) else {
                return Err("--key-file requires a path".into());
            };
            key_file = Some(PathBuf::from(val));
            i += 2;
        } else if artifact.is_none() {
            artifact = Some(PathBuf::from(&args[i]));
            i += 1;
        } else {
            return Err(usage());
        }
    }
    let artifact = artifact.ok_or_else(usage)?;
    Ok((key_file, artifact))
}

fn read_signing_key(key_file: Option<&Path>) -> Result<String, String> {
    let raw = if let Some(path) = key_file {
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
    } else {
        env::var("WATCHR_SIGNING_KEY")
            .map_err(|_| "WATCHR_SIGNING_KEY env var (or --key-file) is required".to_string())?
    };
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Err("signing key is empty".into());
    }
    Ok(trimmed)
}

fn sidecar_sig_path(artifact: &Path) -> PathBuf {
    let mut os = artifact.as_os_str().to_os_string();
    os.push(".sig");
    PathBuf::from(os)
}

fn sha256_hex_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn generate_keypair_b64() -> Result<(String, String), String> {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| "failed to generate Ed25519 keypair".to_string())?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| "generated invalid PKCS#8 keypair".to_string())?;
    let pkcs8_b64 = STANDARD.encode(pkcs8.as_ref());
    let pubkey_b64 = STANDARD.encode(pair.public_key().as_ref());
    Ok((pkcs8_b64, pubkey_b64))
}

fn sign_artifact(pkcs8_b64: &str, artifact: &Path) -> Result<(String, String), String> {
    let pkcs8_bytes = STANDARD
        .decode(pkcs8_b64.trim())
        .map_err(|_| "signing key is not valid base64".to_string())?;
    let pair = Ed25519KeyPair::from_pkcs8(&pkcs8_bytes)
        .map_err(|_| "signing key is not valid PKCS#8 Ed25519".to_string())?;
    let sha256_hex = sha256_hex_file(artifact)
        .map_err(|e| format!("cannot hash {}: {e}", artifact.display()))?;
    let sig = pair.sign(sha256_hex.as_bytes());
    Ok((sha256_hex, STANDARD.encode(sig.as_ref())))
}

fn verify_artifact(pubkey_b64: &str, artifact: &Path, sig_b64: &str) -> Result<String, String> {
    let pk_bytes = STANDARD
        .decode(pubkey_b64.trim())
        .map_err(|_| "public key is not valid base64".to_string())?;
    let sig_bytes = STANDARD
        .decode(sig_b64.trim())
        .map_err(|_| "signature is not valid base64".to_string())?;
    let sha256_hex = sha256_hex_file(artifact)
        .map_err(|e| format!("cannot hash {}: {e}", artifact.display()))?;
    UnparsedPublicKey::new(&ED25519, &pk_bytes)
        .verify(sha256_hex.as_bytes(), &sig_bytes)
        .map_err(|_| "Ed25519 signature verification failed".to_string())?;
    Ok(sha256_hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keygen_sign_and_verify_roundtrip_matches_updater_contract() {
        let (pkcs8_b64, pubkey_b64) = generate_keypair_b64().unwrap();
        let path = env::temp_dir().join(format!("watchr-sign-test-{}", std::process::id()));
        fs::write(&path, b"watchr-release-binary-payload").unwrap();

        let (sha, sig_b64) = sign_artifact(&pkcs8_b64, &path).unwrap();
        let verified_sha = verify_artifact(&pubkey_b64, &path, &sig_b64).unwrap();
        assert_eq!(verified_sha, sha);

        // Tampered artifact must fail signature check even if verified against same sig.
        fs::write(&path, b"tampered-payload").unwrap();
        assert!(verify_artifact(&pubkey_b64, &path, &sig_b64).is_err());

        let _ = fs::remove_file(&path);
    }
}
