use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_postscribe"))
}

#[test]
fn help_and_version_from_the_binary() {
    let help = bin().arg("--help").output().unwrap();
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("FG-01"));
    assert!(text.contains("visible to other users"));
    assert!(help.stderr.is_empty());

    let version = bin().arg("--version").output().unwrap();
    assert!(version.status.success());
    let text = String::from_utf8(version.stdout).unwrap();
    assert!(text.contains("FG-19"));
    assert!(text.starts_with("postscribe "));
}

#[test]
fn renders_postscript_to_png() {
    let dir = std::env::temp_dir().join(format!("postscribe-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("box.ps");
    let dst = dir.join("box.png");
    std::fs::write(&src, b"%!PS\n1 0 0 setrgbcolor 0 0 72 72 rectfill showpage\n").unwrap();
    let run = bin()
        .arg("--media-size")
        .arg("72,72")
        .arg("--set")
        .arg("graphics-antialias=1")
        .arg("--output")
        .arg(&dst)
        .arg(&src)
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let png = std::fs::read(&dst).unwrap();
    assert!(png.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));
    let _ = std::fs::remove_dir_all(&dir);
}
