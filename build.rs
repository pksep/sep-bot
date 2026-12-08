use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    let archive = "assets/browser.tar.gz";
    println!("cargo:rerun-if-changed={archive}");
    let directory = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("browser");
    if directory.exists() {
        fs::remove_dir_all(&directory).expect("clear generated browser assets");
    }
    fs::create_dir_all(&directory).expect("create browser asset directory");
    let status = Command::new("tar")
        .args(["-xzf", archive, "-C"])
        .arg(directory)
        .status()
        .expect("tar is required to unpack browser assets");
    assert!(status.success(), "could not unpack browser assets");
}
