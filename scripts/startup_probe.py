"""Build diagnostic-only variants from disposable copies of the two checkouts."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def insert(path, anchor, code):
    text = path.read_text()
    if text.count(anchor) != 1:
        raise ValueError(f"review probe anchor {anchor!r} in {path}")
    path.write_text(text.replace(anchor, code + "\n" + anchor))


def build(root):
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        for name in ("Cargo.toml", "Cargo.lock"):
            shutil.copy(root / name, work)
        shutil.copytree(root / "crates", work / "crates")
        cli = work / "crates/axon-cli/src/main.rs"
        tui = work / "crates/axon-tui/src"
        view = tui / "ratatui_view.rs"
        with (tui / "lib.rs").open("a") as lib:
            lib.write("""
pub static LOAD: std::sync::OnceLock<[u128; 2]> = std::sync::OnceLock::new();
pub fn stamp() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}
""")
        insert(cli, "    let mut session = match DocumentSession::open_from_fs(",
               "    let opened = axon_tui::stamp();")
        insert(cli, "    if let Err(err) = run_viewer(",
               "    axon_tui::LOAD.set([opened, axon_tui::stamp()]).unwrap();")
        insert(view, "    while !session.viewport.should_quit {", "    let mut first = true;")
        insert(view, "        overlays.poll_background(session);", "        let prepare = crate::stamp();")
        insert(view, "        terminal.draw(|f| {", "        let draw = crate::stamp();")
        insert(view, "        if event::poll(Duration::from_millis(50))?", """
        if first {
            let done = crate::stamp();
            let [start, loaded] = *crate::LOAD.get().unwrap();
            eprintln!("{start} {loaded} {prepare} {draw} {done}");
            first = false;
        }""")
        subprocess.run(["cargo", "build", "--offline", "--locked", "--release", "-p", "axon-cli",
                        "--target-dir", root.resolve() / "target/probe"], cwd=work, check=True)


if __name__ == "__main__":
    for checkout in sys.argv[1:]:
        build(Path(checkout))
