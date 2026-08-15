#!/usr/bin/env python3
"""Publish the workspace crates to the Forgejo Cargo registry.

Forgejo's cargo index advertises `auth-required: false`, which makes `cargo publish`
skip sending the token (→ 401). So we do what cargo does — package the crate and PUT
the framed body to the registry's publish endpoint — but with the token attached
ourselves. Dependency metadata is derived from `cargo metadata` so it stays correct.

Env:
  CARGO_REGISTRIES_HARNESS_TOKEN  Forgejo token with write:package (required)
  HARNESS_REGISTRY_API            registry API base (default: the Tailnet Forgejo)
"""
import json, os, struct, subprocess, sys, urllib.request, urllib.error

API = os.environ.get("HARNESS_REGISTRY_API", "http://100.113.110.34:3001/api/packages/Muk/cargo")
NEW = API + "/api/v1/crates/new"
TOKEN = os.environ["CARGO_REGISTRIES_HARNESS_TOKEN"]
# Published-name crates; deps on these resolve from THIS registry (self-contained).
INTERNAL = {"harnessd-proto", "harnessd-core"}
ORDER = ["harnessd-proto", "harnessd-core", "harnessd", "harnessd-tui", "harnessd-relay"]

meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"]))
PKGS = {p["name"]: p for p in meta["packages"]}


def deps_for(pkg):
    out = []
    for d in pkg["dependencies"]:
        if d["kind"] == "dev":
            continue  # dev-deps aren't needed by consumers
        out.append({
            "name": d["name"],
            "version_req": d["req"],
            "features": d["features"],
            "optional": d["optional"],
            "default_features": d["uses_default_features"],
            "target": d["target"],
            "kind": d["kind"] or "normal",
            # In an index entry, a dep's `registry` is null when it lives in the SAME
            # registry as the crate, and the other registry's index URL otherwise. Our
            # internal crates are same-registry (null); everything else is crates.io.
            "registry": None if d["name"] in INTERNAL else "https://github.com/rust-lang/crates.io-index",
            "explicit_name_in_toml": d["rename"] or d["name"],
        })
    return out


def publish(name):
    pkg = PKGS[name]
    vers = pkg["version"]
    subprocess.check_call(["cargo", "package", "-p", name, "--no-verify", "--allow-dirty", "--quiet"])
    crate = open(f"target/package/{name}-{vers}.crate", "rb").read()
    body_meta = {
        "name": name, "vers": vers, "deps": deps_for(pkg),
        "features": pkg.get("features", {}) or {},
        "authors": pkg.get("authors", []) or [],
        "description": pkg.get("description"),
        "documentation": pkg.get("documentation"),
        "homepage": pkg.get("homepage"),
        "readme": None, "readme_file": None,
        "keywords": pkg.get("keywords", []) or [],
        "categories": pkg.get("categories", []) or [],
        "license": pkg.get("license"),
        "license_file": pkg.get("license_file"),
        "repository": pkg.get("repository"),
        "badges": {}, "links": None,
    }
    mj = json.dumps(body_meta).encode()
    body = struct.pack("<I", len(mj)) + mj + struct.pack("<I", len(crate)) + crate
    req = urllib.request.Request(NEW, data=body, method="PUT", headers={
        "Authorization": f"Bearer {TOKEN}", "Content-Type": "application/octet-stream"})
    try:
        r = urllib.request.urlopen(req)
        print(f"  {name} {vers}: OK {r.status}")
    except urllib.error.HTTPError as e:
        txt = e.read().decode()
        if e.code in (400, 409) and ("already exist" in txt.lower() or "same version" in txt.lower()):
            print(f"  {name} {vers}: already published — skipping")
        else:
            print(f"  {name} {vers}: FAILED {e.code} {txt}")
            sys.exit(1)


if __name__ == "__main__":
    print(f"publishing to {API}")
    for c in ORDER:
        publish(c)
    print("done")
