#!/usr/bin/env python3
"""앱에 들어가는 모든 크레이트의 라이선스 문구를 모은다.

사용법: third_party.py <출력 파일> <대상 트리플> <Cargo.toml>...
"""
import json
import pathlib
import subprocess
import sys

NAMES = ("license", "licence", "copying", "notice", "unlicense", "copyright", "ofl", "ufl")


def packages(manifest, target):
    """실행 파일에 들어가는 크레이트(개발·빌드 전용 제외)"""
    out = subprocess.run(
        ["cargo", "metadata", "--format-version=1", "--locked",
         "--filter-platform", target, "--manifest-path", manifest],
        check=True, capture_output=True, text=True).stdout
    data = json.loads(out)
    by_id = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    seen, todo = set(), [data["resolve"]["root"]]
    while todo:
        current = todo.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    return [by_id[i] for i in seen]


def main():
    output, target, *manifests = sys.argv[1:]
    found = {}
    for manifest in manifests:
        for package in packages(manifest, target):
            if package["name"] != "falclone":
                found[(package["name"], package["version"])] = package
    texts, listing = {}, []
    for (name, version), package in sorted(found.items()):
        label = f"{name} {version}"
        license_name = package.get("license") or "라이선스 파일 참고"
        listing.append(f"- {label} ({license_name}) {package.get('repository') or ''}".rstrip())
        root = pathlib.Path(package["manifest_path"]).parent
        for path in sorted([*root.glob("*"), *root.glob("*/*")]):
            if path.suffix in (".rs", ".toml", ".ttf", ".html"):
                continue
            if path.is_file() and path.name.lower().startswith(NAMES):
                text = path.read_text(encoding="utf-8", errors="replace").strip()
                texts.setdefault(text, []).append(label)
    lines = ["Falclone에 들어 있는 오픈 소스 소프트웨어", "", *listing]
    for text, users in texts.items():
        lines += ["", "=" * 78, ", ".join(users), "=" * 78, "", text]
    pathlib.Path(output).write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"{len(found)}개 크레이트, 문구 {len(texts)}종 → {output}")


main()
