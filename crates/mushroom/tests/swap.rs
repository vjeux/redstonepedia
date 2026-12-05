//! `mushroom commission --out F --swap P`: a build appearing at P takes over the run in the same
//! process at the next chunk boundary, and the run resumes where it stopped.

use std::process::Command;

/// The swap file is there before the first chunk: the run hands over at once (renaming it to
/// P-UNIX), and the new process, with the same arguments, runs every chunk.
#[test]
fn a_new_build_at_swap_takes_over_the_run() {
    let dir = std::env::temp_dir().join(format!("mushroom-swap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (out, swap) = (dir.join("c.tsv"), dir.join("next"));
    std::fs::copy(env!("CARGO_BIN_EXE_mushroom"), &swap).unwrap();
    let r = Command::new(env!("CARGO_BIN_EXE_mushroom"))
        .args(["commission", "--base", "2842694665390", "--worlds", "5", "--chunk", "2", "--threads", "4"])
        .arg("--out")
        .arg(&out)
        .arg("--swap")
        .arg(&swap)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&r.stdout);
    assert!(r.status.success(), "{log}");
    assert_eq!(log.matches("swap: new binary").count(), 1, "{log}");
    assert!(!swap.exists(), "the swap file is renamed away");
    let renamed = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("next-")).count();
    assert_eq!(renamed, 1);
    let prog = std::fs::read_to_string(dir.join("c.tsv.progress")).unwrap();
    assert_eq!(prog, "r 2842694665390 2842694665392\nr 2842694665392 2842694665394\nr 2842694665394 2842694665395\n");
    assert!(std::fs::read_to_string(&out).unwrap().starts_with("2842694665392\t9370288\t"));
    std::fs::remove_dir_all(&dir).unwrap();
}
