"""Checks the structured patch-notes helpers (nothing is built or published, no network).

    python tools/test_notes_tools.py

- tools/backfill_notes.py: classification, player wording, idempotence on structured bodies.
- every game's tools/release.py (when the repo is on this PC): `--notes "New: a | Fix: b | Change: c"`
  gives the same sections as the backfill, so old and new releases look alike in the launcher.
"""
import importlib.util
import sys
from pathlib import Path

sys.dont_write_bytecode = True  # never leave __pycache__ in the game repos

ROOT = Path(__file__).resolve().parent.parent
HOME = Path.home()
GAMES = [HOME / "Documents" / "Claws & Magic", HOME / "Desktop" / "PopenRush", HOME / "Desktop" / "PonySide Rust"]


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader, path
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


bf = load("backfill_notes", ROOT / "tools" / "backfill_notes.py")
SAMPLE = "New: Kirin species | Fix: camera no longer clips | Change: faster bots | Plain one | Fixed: crash on exit | New hero: Lila"
EXPECTED = {"New": ["Kirin species"], "Changes": ["Faster bots", "Plain one", "New hero: Lila"], "Fixes": ["Camera no longer clips", "Crash on exit"]}


def test_backfill_rules():
    assert bf.structured_notes(SAMPLE) == EXPECTED, bf.structured_notes(SAMPLE)
    assert bf.classify("New map: RiverFort")[0] == "New"
    assert bf.classify("Controller support (Xbox-style)")[0] == "New"
    assert bf.classify("Fixed jumps that could leave you stuck")[0] == "Fixes"
    assert bf.classify("Fixed: your companion could appear twice") == ("Fixes", "your companion could appear twice")
    assert bf.classify("NPCs with nothing to say no longer greet you")[0] == "Fixes"
    assert bf.classify("Golden Marble's statue is a stone Sentinel again")[0] == "Fixes"
    assert bf.classify("Dialogue: press once to show the whole line, again to continue")[0] == "Changes"
    assert bf.classify("No more automatic respawn: pick your spawn point")[0] == "Changes"
    assert bf.classify("Wall crashes: the pony blows up")[0] == "Changes"
    assert bf.classify("Bow: release the string at any moment")[0] == "Changes"
    assert bf.player_wording("PBR textures (ambientCG, CC0) on every map.") == "Realistic textures on every map"
    s = bf.build_sections(["New hero: Lila", "Faster bots", "Fixed the camera"])
    body = bf.notes_markdown(s)
    assert body == "## New\n- New hero: Lila\n\n## Changes\n- Faster bots\n\n## Fixes\n- Fixed the camera", body
    assert bf.is_structured(body) and not bf.is_structured("- a\n- b") and not bf.is_structured("")
    assert bf.structured_notes(body) == s, "a structured body parses back to the same sections"
    assert bf.build_sections(["3 tracks", "Fixed X"], first=True) == {"New": ["3 tracks"], "Changes": [], "Fixes": ["Fixed X"]}
    assert bf.bullets_of("Intro\n\n- a\n  continued\n* b\n") == ["a continued", "b"]
    assert bf.is_poor("", "T") and bf.is_poor("T", "T") and not bf.is_poor("- x", "T")


def test_game_release_scripts_match():
    found = 0
    for game in GAMES:
        path = game / "tools" / "release.py"
        if not path.exists():
            continue
        found += 1
        rel = load(f"release_{found}", path)
        s = rel.structured_notes(SAMPLE)
        assert s == EXPECTED, (path, s)
        assert rel.notes_markdown(s) == bf.notes_markdown(s), path
        assert rel.flat_notes(s) == ["Kirin species", "Faster bots", "Plain one", "New hero: Lila",
                                     "Fixed: camera no longer clips", "Fixed: crash on exit"], (path, rel.flat_notes(s))
        assert rel.structured_notes("## New\n- a\n- b\n\nFixes:\n- c\n## Changes\n* d") == {"New": ["A", "B"], "Changes": ["D"], "Fixes": ["C"]}
        assert rel.notes_markdown(rel.structured_notes("")) == ""
    print(f"{found} game release scripts checked")


if __name__ == "__main__":
    test_backfill_rules()
    test_game_release_scripts_match()
    print("notes tools OK")
    sys.exit(0)
