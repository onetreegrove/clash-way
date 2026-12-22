use minisign_verify::{PublicKey, Signature};
use std::{env, fs, path::Path};

fn main() {
    let args: Vec<_> = env::args().collect();
    let key = PublicKey::decode(&fs::read_to_string(&args[1]).unwrap()).unwrap();
    let sig = Signature::decode(&fs::read_to_string(&args[2]).unwrap()).unwrap();
    let mut archive = fs::read(&args[3]).unwrap();
    key.verify(&archive, &sig, true).unwrap();
    let file = Path::new(&args[3]).file_name().unwrap().to_str().unwrap();
    assert!(sig.trusted_comment().split('\t').any(|s| s == format!("file:{file}")));
    archive[0] ^= 1;
    assert!(key.verify(&archive, &sig, true).is_err());
    println!("Verified signed archive and rejected tampered copy: {file}");
}
