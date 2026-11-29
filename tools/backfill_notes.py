"""Rewrites the GitHub release notes of every builds repo into the structured patch-notes format
the Rosace Launcher shows (and the games' tools/release.py now write):

    ## New
    - ...

    ## Changes
    - ...

    ## Fixes
    - ...

    python tools/backfill_notes.py                 # preview only: writes tools/backfill_preview.md + tools/backfill_plan.json
    python tools/backfill_notes.py --repo RosacePony/PopenRush-builds   # one repo
    python tools/backfill_notes.py --apply         # apply the reviewed plan with `gh release edit --notes-file`

Sources per release, in order: a hand-written entry in tools/backfill_overrides.json (prose or
internal QA bodies, e.g. Rosace Studio) -> the current body's bullets -> when the body is empty or
poor, the game's in-game changelog (assets/changelog.json) -> the source repo's `git log` between
the previous tag and this one. Bullets are classified into New / Changes / Fixes (explicit
"New:" / "Fix:" / "Change:" prefixes win; plain bullets default to Changes), a few technical words
are replaced with player wording, and anything still looking internal is flagged in the preview.
Bodies that are already structured are kept as they are (the script is idempotent).

--apply never recomputes: it applies exactly the bodies of the last preview (backfill_plan.json)
and skips a release whose body changed on GitHub since the preview. Needs `gh auth status` OK.
"""
import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GH = shutil.which("gh") or r"C:\Program Files\GitHub CLI\gh.exe"
HOME = Path.home()
OVERRIDES = ROOT / "tools" / "backfill_overrides.json"
PREVIEW = ROOT / "tools" / "backfill_preview.md"
PLAN = ROOT / "tools" / "backfill_plan.json"

REPOS = [
    {"repo": "RosacePony/ClawsAndMagic-builds", "name": "Claws & Magic",
     "changelog": HOME / "Documents" / "Claws & Magic" / "assets" / "changelog.json",
     "source": HOME / "Documents" / "Claws & Magic"},
    {"repo": "RosacePony/PopenRush-builds", "name": "PopenRush", "source": HOME / "Desktop" / "PopenRush"},
    {"repo": "RosacePony/PonySide-builds", "name": "PonySide",
     "changelog": HOME / "Desktop" / "PonySide Rust" / "assets" / "changelog.json",
     "source": HOME / "Desktop" / "PonySide Rust"},
    {"repo": "RosacePony/RosaceStudio-builds", "name": "Rosace Studio"},
    {"repo": "RosacePony/RosaceLan", "name": "RosaceLan"},
]

SECTIONS = ("New", "Changes", "Fixes")
SECTION_WORDS = {
    "new": "New", "add": "New", "added": "New", "feature": "New", "features": "New",
    "change": "Changes", "changes": "Changes", "changed": "Changes", "improved": "Changes",
    "improvement": "Changes", "improvements": "Changes", "balance": "Changes", "tweak": "Changes", "tweaks": "Changes",
    "fix": "Fixes", "fixes": "Fixes", "fixed": "Fixes", "bugfix": "Fixes", "bugfixes": "Fixes",
}
NEW_RE = re.compile(r"(?i)^(new|added|adds|introducing|first release|now available)\b|^[^:]{1,40}:\s*(new|added)\b|^\w+ support\b|^online multiplayer\b")
FIX_RE = re.compile(r"(?i)^(fixed|fixes|fix|bugfix)\b|^[^:]{1,40}:\s*fixed\b|\bno longer\b|\bno more (gaps|holes|flicker\w*|see-through|stuck)\b|\bagain\s*$|\b(visible|works?|shows?) again\b|\bcrash(es|ed)? (when|on|at|after|while)\b|\b(bugs?|glitch(es)?|stuck)\b|\bfixes\s*$|\bback\s*$|\bhave their \w+ back\b")
# Technical words -> player wording (whole-phrase, case-insensitive).
REPLACEMENTS = [
    (r"PBR textures \(ambientCG, CC0\)", "Realistic textures"),
    (r"\bchunked LODs\b", "smoother distant scenery"),
    (r"\bwith a fist hitbox\b", "that land where your fists hit"),
    (r"\bis now synced\b", "now shows the same for every player"),
    (r"\bare now fully rigged\b", "are now fully animated"),
    (r", all drawn with new custom shaders\b", ", all with new visual effects"),
    (r"\bget a proper shader with\b", "get a proper effect with"),
    (r"\bshader effects\b", "visual effects"),
    (r"\bnow rebuilt in Rust\b", "now rebuilt from the ground up"),
]
JARGON_RE = re.compile(r"(?i)\b(shaders?|LODs?|PBR|ECS|refactor\w*|commits?|cargo|regressions?|api|json|async|worker|structs?|bevy|iced|wgpu|gltf|glb|navmesh|netcode|telemetry|DLL|debug|clippy|CI|PR|headless|repo)\b")
GIT_SKIP_RE = re.compile(r"(?i)^(release v|merge|wip|tmp|bump|chore|ci\b|test|tests\b|docs?\b|readme|clippy|fmt|lint)|\b(refactor|smoke|clippy|cargo|crate|bevy|tooling|script|ci|deps?)\b")


# ---- notes model (same rules as the games' tools/release.py) -------------------------------------

def structured_notes(notes):
    """Notes -> {"New": [...], "Changes": [...], "Fixes": [...]}; "Fix: x" prefixes and "## Fixes" lines pick the section."""
    sections = {s: [] for s in SECTIONS}
    current = None
    for part in re.split(r"\s+\|\s+|\r?\n", notes or ""):
        t = part.strip()
        head = re.fullmatch(r"#{1,6}\s*(.+?)\s*#*", t)
        if head:
            current = SECTION_WORDS.get(head.group(1).strip().rstrip(":").strip().lower(), current)
            continue
        t = re.sub(r"^[-*+]\s+", "", t).strip()
        if not t or t in ("-", "*", "+"):
            continue
        m = re.match(r"^\[?([A-Za-z]+)\]?\s*:\s*(.*)$", t)
        if m and m.group(1).lower() in SECTION_WORDS:
            section, t = SECTION_WORDS[m.group(1).lower()], m.group(2).strip()
            if not t:
                current = section
                continue
        else:
            section = current or "Changes"
        sections[section].append(t[:1].upper() + t[1:])
    return sections


def notes_markdown(sections):
    return "\n\n".join(f"## {s}\n" + "\n".join(f"- {b}" for b in sections[s]) for s in SECTIONS if sections[s])


def is_structured(body):
    """Already has at least one ## New / ## Changes / ## Fixes heading and nothing outside bullets/headings."""
    lines = [l.strip() for l in clean(body).split("\n") if l.strip()]
    heads = [l for l in lines if re.fullmatch(r"#{1,6}\s*(New|Changes|Fixes)", l)]
    return bool(heads) and all(l.startswith(("#", "- ")) for l in lines)


def clean(body):
    return (body or "").replace("\ufeff", "").replace("\r\n", "\n").replace("\r", "\n").strip()


def player_wording(text):
    text = text.strip().rstrip(".").strip()
    for pat, rep in REPLACEMENTS:
        text = re.sub(pat, rep, text, flags=re.I)
    return text[:1].upper() + text[1:]


def classify(text):
    """(section, text) for one plain bullet: explicit prefix, then New/Fix wording, else Changes."""
    m = re.match(r"^\[?([A-Za-z]+)\]?\s*:\s*(.+)$", text)
    if m and m.group(1).lower() in SECTION_WORDS:
        return SECTION_WORDS[m.group(1).lower()], m.group(2).strip()
    if NEW_RE.search(text):
        return "New", text
    if FIX_RE.search(text):
        return "Fixes", text
    return "Changes", text


def bullets_of(body):
    """Bullet lines of a body (continuation lines joined); [] when the body has no bullets."""
    out = []
    for line in clean(body).split("\n"):
        t = line.strip()
        if re.match(r"^[-*+]\s+", t):
            out.append(re.sub(r"^[-*+]\s+", "", t))
        elif t and out and line.startswith((" ", "\t")):
            out[-1] += " " + t
    return [b for b in out if b.strip()]


def is_poor(body, title):
    b = clean(body)
    return not b or b == title or (len(b) < 15 and not bullets_of(b))


def build_sections(bullets, first=False):
    """Classified, reworded sections; in a title's first release everything that isn't a fix is New."""
    sections = {s: [] for s in SECTIONS}
    for b in bullets:
        section, text = classify(b.strip())
        if first and section == "Changes":
            section = "New"
        sections[section].append(player_wording(text))
    return sections


# ---- sources --------------------------------------------------------------------------------------

def gh_json(path):
    out = subprocess.run([GH, "api", path], capture_output=True, text=True, encoding="utf-8")
    if out.returncode != 0:
        return None, (out.stderr or out.stdout).strip()
    return json.loads(out.stdout), None


def list_releases(repo):
    releases, page = [], 1
    while True:
        data, err = gh_json(f"repos/{repo}/releases?per_page=100&page={page}")
        if data is None:
            return None, err
        releases += [r for r in data if not r.get("draft")]
        if len(data) < 100:
            return releases, None
        page += 1


def load_changelog(path):
    try:
        return {e["version"]: e.get("notes") or [] for e in json.loads(Path(path).read_text(encoding="utf-8"))}
    except (OSError, ValueError, KeyError, TypeError):
        return {}


def git_log_bullets(src, prev_tag, tag):
    if not src or not Path(src).exists() or not prev_tag:
        return []
    def has(t):
        return subprocess.run(["git", "-C", str(src), "rev-parse", "-q", "--verify", f"refs/tags/{t}"], capture_output=True).returncode == 0
    if not (has(prev_tag) and has(tag)):
        return []
    out = subprocess.run(["git", "-C", str(src), "log", "--no-merges", "--format=%s", f"{prev_tag}..{tag}"],
                         capture_output=True, text=True, encoding="utf-8").stdout
    return [s.strip() for s in out.splitlines() if s.strip() and not GIT_SKIP_RE.search(s)]


def plan_repo(cfg, overrides):
    repo = cfg["repo"]
    releases, err = list_releases(repo)
    if releases is None:
        return {"repo": repo, "name": cfg["name"], "skipped": f"no public releases ({err.splitlines()[0] if err else 'not found'})", "items": []}
    changelog = load_changelog(cfg["changelog"]) if cfg.get("changelog") else {}
    by_date = sorted(releases, key=lambda r: r.get("published_at") or "")
    prev_tag = {r["tag_name"]: (by_date[i - 1]["tag_name"] if i else None) for i, r in enumerate(by_date)}
    items = []
    for r in sorted(releases, key=lambda r: r.get("published_at") or "", reverse=True):
        tag, old = r["tag_name"], r.get("body") or ""
        title = r.get("name") or tag
        flags = []
        if tag in overrides.get(repo, {}):
            sections = {s: list(overrides[repo][tag].get(s, [])) for s in SECTIONS}
            source = "override (tools/backfill_overrides.json)"
        elif is_structured(old):
            sections = structured_notes(clean(old))
            source = "already structured"
        else:
            bullets = bullets_of(old)
            source = "release body"
            if not bullets and is_poor(old, title):
                bullets = list(changelog.get(tag.lstrip("v"), []))
                source = "in-game changelog.json"
                if not bullets:
                    bullets = git_log_bullets(cfg.get("source"), prev_tag[tag], tag)
                    source = "git log (review the wording)"
                    if bullets:
                        flags.append("written from commit messages")
            elif not bullets:
                # Prose body without bullets: one bullet per paragraph.
                bullets = [re.sub(r"\s+", " ", p).strip() for p in clean(old).split("\n\n") if p.strip()]
                source = "release body (prose)"
                flags.append("prose body: consider an override")
            sections = build_sections(bullets, first=prev_tag[tag] is None and tag.lstrip("v") in ("0.1.0", "1.0.0"))
        new = notes_markdown(sections)
        for s in SECTIONS:
            for b in sections[s]:
                for m in JARGON_RE.finditer(b):
                    flags.append(f"jargon? '{m.group(0)}' in: {b[:80]}")
        if not new:
            flags.append("no notes found: left unchanged")
        items.append({
            "tag": tag, "title": title, "date": (r.get("published_at") or "")[:10], "source": source,
            "old": old, "old_sha": hashlib.sha256(old.encode("utf-8")).hexdigest(), "new": new,
            "changed": bool(new) and clean(new) != clean(old), "flags": flags,
            "counts": {s: len(sections[s]) for s in SECTIONS},
        })
    return {"repo": repo, "name": cfg["name"], "items": items}


# ---- preview / apply --------------------------------------------------------------------------

def preview_md(plans):
    total = sum(len(p["items"]) for p in plans)
    changed = sum(i["changed"] for p in plans for i in p["items"])
    out = ["# Release notes backfill preview", "",
           f"{changed} of {total} releases would be rewritten. Nothing has been changed on GitHub.", "",
           "Apply exactly this preview with:", "", "```", "python tools/backfill_notes.py --apply", "```", "",
           "Edit `tools/backfill_overrides.json` to hand-write any release, then run the preview again.", ""]
    for p in plans:
        out += [f"## {p['name']} ({p['repo']})", ""]
        if p.get("skipped"):
            out += [f"Skipped: {p['skipped']}.", ""]
            continue
        n = sum(i["changed"] for i in p["items"])
        out += [f"{len(p['items'])} releases, {n} to rewrite.", ""]
        for i in p["items"]:
            c = i["counts"]
            state = "REWRITE" if i["changed"] else "unchanged"
            out += [f"### {i['title']} ({i['tag']}, {i['date']}): {state}", "",
                    f"Source: {i['source']} | New {c['New']}, Changes {c['Changes']}, Fixes {c['Fixes']}", ""]
            for f in i["flags"]:
                out.append(f"> WARNING: {f}")
            if i["flags"]:
                out.append("")
            if i["changed"]:
                out += ["**After:**", "", i["new"], "", "<details><summary>Before</summary>", "", "```text", clean(i["old"]) or "(empty)", "```", "", "</details>", ""]
    return "\n".join(out) + "\n"


def apply(plan_path):
    if not plan_path.exists():
        sys.exit(f"{plan_path} not found: run the preview first")
    plans = json.loads(plan_path.read_text(encoding="utf-8"))
    done = skipped = 0
    with tempfile.TemporaryDirectory() as d:
        for p in plans:
            for i in p["items"]:
                if not i["changed"]:
                    continue
                cur, err = gh_json(f"repos/{p['repo']}/releases/tags/{i['tag']}")
                if cur is None:
                    print(f"skip {p['repo']} {i['tag']}: {err}")
                    skipped += 1
                    continue
                if hashlib.sha256((cur.get("body") or "").encode("utf-8")).hexdigest() != i["old_sha"]:
                    print(f"skip {p['repo']} {i['tag']}: body changed on GitHub since the preview (run the preview again)")
                    skipped += 1
                    continue
                f = Path(d) / f"{i['tag']}.md"
                f.write_text(i["new"] + "\n", encoding="utf-8")
                r = subprocess.run([GH, "release", "edit", i["tag"], "-R", p["repo"], "--notes-file", str(f)])
                if r.returncode == 0:
                    print(f"updated {p['repo']} {i['tag']}")
                    done += 1
                else:
                    print(f"FAILED {p['repo']} {i['tag']}")
                    skipped += 1
    print(f"{done} releases updated, {skipped} skipped")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--apply", action="store_true", help="apply the last preview (backfill_plan.json) with gh release edit")
    ap.add_argument("--repo", action="append", help="only this builds repo (owner/name); repeatable")
    ap.add_argument("--out", type=Path, default=PREVIEW, help=f"preview file (default {PREVIEW})")
    ap.add_argument("--plan", type=Path, default=PLAN, help=f"plan file (default {PLAN})")
    a = ap.parse_args()
    if a.apply:
        return apply(a.plan)
    overrides = {k: v for k, v in json.loads(OVERRIDES.read_text(encoding="utf-8")).items() if not k.startswith("_")} if OVERRIDES.exists() else {}
    repos = [c for c in REPOS if not a.repo or c["repo"] in a.repo]
    plans = [plan_repo(c, overrides) for c in repos]
    a.plan.write_text(json.dumps(plans, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    a.out.write_text(preview_md(plans), encoding="utf-8")
    for p in plans:
        if p.get("skipped"):
            print(f"{p['repo']}: skipped ({p['skipped']})")
        else:
            print(f"{p['repo']}: {len(p['items'])} releases, {sum(i['changed'] for i in p['items'])} to rewrite, "
                  f"{sum(bool(i['flags']) for i in p['items'])} flagged")
    print(f"preview: {a.out}\nplan:    {a.plan}\napply:   python tools/backfill_notes.py --apply")


if __name__ == "__main__":
    main()
