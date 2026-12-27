"""Produce reviewed, reproducible SPDX 2.3 Cargo source/build graphs offline.

No claim about linked machine code, OS libraries, fonts, runtime executables,
or license conclusions. Snapshot timestamp is the actual inventory review date.
"""
import argparse
import csv
from datetime import datetime, timezone
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SNAPSHOT = ROOT / "docs/sbom-reviewed.json"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
TARGETS = [
    ("axon-cli", "x86_64-unknown-linux-gnu"),
    ("axon-cli", "x86_64-pc-windows-msvc"),
    ("axon-cli", "aarch64-apple-darwin"),
    ("axon-cli", "x86_64-apple-darwin"),
    ("axon-web", "wasm32-unknown-unknown"),
]
HEX = re.compile(r"[0-9a-f]{64}\Z")
TREE = re.compile(r"^(\d+)([A-Za-z0-9_-]+) v(\S+)(?: .*)?$")


def require(value, message):
    if not value:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def serialized(data):
    return (json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode("utf-8")


def canonical_bytes(path):
    return path.read_bytes().replace(b"\r\n", b"\n")


def inputs():
    lock_bytes = canonical_bytes(ROOT / "Cargo.lock")
    evidence_bytes = canonical_bytes(ROOT / "docs/dependencies.csv")
    lock = {}
    for item in tomllib.loads(lock_bytes.decode("utf-8"))["package"]:
        key = (item["name"], item["version"])
        require(key not in lock, f"ambiguous package identity {key}")
        require(item.get("source") in (None, REGISTRY), f"unreviewed source {key}")
        if not item.get("source"):
            require(item["name"].startswith("axon-"), f"unreviewed local package {key}")
        lock[key] = item
    evidence = {}
    for item in csv.DictReader(io.StringIO(evidence_bytes.decode("utf-8"))):
        key = (item["package"], item["version"])
        require(key not in evidence and key in lock, f"unexpected evidence {key}")
        require(item["source"] == REGISTRY == lock[key].get("source")
                and item["sha256"] == lock[key].get("checksum")
                and HEX.fullmatch(item["sha256"])
                and item["evidence"] in ("archive", "manifest-only")
                and item["spdx"], f"stale package evidence {key}")
        evidence[key] = item
    require(set(evidence) == {key for key, item in lock.items() if item.get("source")}, "incomplete lock evidence")
    return lock, evidence, digest(lock_bytes), digest(evidence_bytes)


def parse_tree(output, expected):
    """Read Cargo's depth prefix, not the absolute local path in {p}."""
    stack, nodes, edges = [], set(), set()
    for line in output.splitlines():
        match = TREE.fullmatch(line)
        require(match is not None, f"unrecognized Cargo tree row: {line!r}")
        depth, name, version = match.groups()
        depth = int(depth)
        require(depth <= len(stack), "invalid graph depth")
        node = (name, version)
        if depth == 0:
            require(not nodes and name == expected, "unexpected Cargo graph root")
            root = node
        else:
            edges.add((stack[depth-1], node))
        stack = stack[:depth]
        stack.append(node)
        nodes.add(node)
    require(bool(nodes), "empty Cargo graph")
    return root, nodes, edges


def graph(package, target):
    require((package, target) in TARGETS, f"unreviewed graph {package}/{target}")
    output = subprocess.check_output(
        ["cargo", "tree", "--locked", "--offline", "-p", package, "--target", target,
         "--edges", "normal,build", "--prefix", "depth", "--no-dedupe", "--format", "{p}"],
        cwd=ROOT, text=True)
    return parse_tree(output, package)


def package_id(key):
    return "SPDXRef-Package-" + digest(("\0".join(key)).encode())[:24]


def inventory(root, nodes, edges, lock, evidence):
    require(root in nodes, "root absent")
    require(all(a in nodes and b in nodes for a,b in edges), "dangling edge")
    packages, relationships = [], []
    for key in sorted(nodes):
        require(key in lock, f"unlocked graph package {key}")
        name, version = key
        item = {"SPDXID":package_id(key), "name":name, "versionInfo":version,
                "downloadLocation":"NOASSERTION", "filesAnalyzed":False,
                "licenseConcluded":"NOASSERTION", "copyrightText":"NOASSERTION"}
        if lock[key].get("source"):
            reviewed=evidence[key]
            # Refuse a selected graph with known missing archive notices.
            require(reviewed["evidence"]=="archive", f"selected package lacks archive evidence: {key}")
            item.update(packageFileName=f"{name}-{version}.crate",
                        downloadLocation=f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
                        checksums=[{"algorithm":"SHA256","checksumValue":reviewed["sha256"]}],
                        licenseDeclared=reviewed["spdx"],
                        externalRefs=[{"referenceCategory":"PACKAGE-MANAGER","referenceType":"purl",
                                       "referenceLocator":f"pkg:cargo/{name}@{version}"}],
                        comment="Crates.io source archive checksum and declared license; not a binary hash.")
        else:
            item.update(licenseDeclared="Apache-2.0",comment="Unpublished Axon workspace package.")
        packages.append(item)
    ids = {p["SPDXID"] for p in packages}
    require(len(ids)==len(packages),"SPDX identifier collision")
    relationships.append({"spdxElementId":"SPDXRef-DOCUMENT","relationshipType":"DESCRIBES",
                          "relatedSpdxElement":package_id(root)})
    relationships.extend({"spdxElementId":package_id(a),"relationshipType":"DEPENDS_ON",
                          "relatedSpdxElement":package_id(b)} for a,b in sorted(edges))
    return {"packages":packages, "relationships":relationships,
            "documentDescribes":[package_id(root)]}


def build_graph(package,target,lock,evidence):
    root,nodes,edges=graph(package,target)
    inv=inventory(root,nodes,edges,lock,evidence)
    record={"package":package,"target":target,"packages":len(nodes),"dependency_edges":len(edges),
            "sha256":digest(serialized(inv))}
    return record,inv


def validate_created(value):
    require(isinstance(value,str), "missing review timestamp")
    parsed=datetime.strptime(value,"%Y-%m-%dT%H:%M:%SZ")
    require(parsed.strftime("%Y-%m-%dT%H:%M:%SZ")==value,"noncanonical review timestamp")


def read_snapshot(lock_hash,evidence_hash):
    data=json.loads(SNAPSHOT.read_text(encoding="utf-8"))
    require(data.get("schema")==1 and data.get("lock_sha256")==lock_hash
            and data.get("license_inventory_sha256")==evidence_hash, "stale SBOM snapshot inputs")
    validate_created(data.get("created"))
    rows=data.get("graphs")
    require(isinstance(rows,list) and [(r.get("package"),r.get("target")) for r in rows]==TARGETS,
            "missing, duplicate or unexpected reviewed targets")
    for row in rows:
        require(HEX.fullmatch(row.get("sha256","")) and type(row.get("packages")) is int
                and row["packages"]>0 and type(row.get("dependency_edges")) is int
                and row["dependency_edges"]>=0, "invalid reviewed graph record")
    return data


def refresh():
    lock,evidence,lock_hash,ev_hash=inputs()
    rows=[build_graph(p,t,lock,evidence)[0] for p,t in TARGETS]
    new={"schema":1,"created":datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
         "lock_sha256":lock_hash,"license_inventory_sha256":ev_hash,"graphs":rows}
    if SNAPSHOT.exists():
        try:
            prior=read_snapshot(lock_hash,ev_hash)
            if prior["graphs"]==rows:
                new["created"]=prior["created"]
        except (ValueError,KeyError,TypeError):
            pass
    SNAPSHOT.write_bytes(serialized(new))


def emit(package,target,expected_lock_hash=None):
    lock,evidence,lock_hash,ev_hash=inputs()
    if expected_lock_hash is not None:
        require(lock_hash==expected_lock_hash,"SBOM lock differs from package commit")
    snapshot=read_snapshot(lock_hash,ev_hash)
    record,inv=build_graph(package,target,lock,evidence)
    require(record in snapshot["graphs"],f"stale reviewed SBOM graph {package}/{target}")
    created=snapshot["created"]
    document={"spdxVersion":"SPDX-2.3","dataLicense":"CC0-1.0","SPDXID":"SPDXRef-DOCUMENT",
              "name":f"Axon {package} {target} locked dependency graph",
              "documentNamespace":f"https://github.com/uranium89/axon/spdx/{package}/{target}/{record['sha256']}/{created.replace(':','')}",
              "creationInfo":{"created":created,"creators":["Tool: axon-spdx-1.0"],
                              "comment":"Timestamp of reviewed graph snapshot; repeated emission is deterministic."},
              "comment":f"Canonical Cargo.lock SHA-256 {lock_hash}; normal and build Cargo edges, not a linked binary/runtime inventory. License declarations are not legal conclusions. See package BUILD.json for its exact commit and artifact provenance.",
              **inv}
    return serialized(document)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    modes=parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--refresh",action="store_true")
    modes.add_argument("--check-lock",action="store_true")
    modes.add_argument("--check",action="store_true")
    modes.add_argument("--emit",action="store_true")
    parser.add_argument("--package")
    parser.add_argument("--target")
    parser.add_argument("--output",type=Path)
    args=parser.parse_args()
    if args.refresh:
        refresh()
        print("Reviewed SBOM snapshots refreshed")
    elif args.check_lock:
        _,_,lh,eh=inputs()
        read_snapshot(lh,eh)
        print("Reviewed SBOM lock/evidence current")
    elif args.check:
        if args.package or args.target:
            require(args.package and args.target,"specify both package and target")
            graphs=[(args.package,args.target)]
        else:
            graphs=TARGETS
        for p,t in graphs:
            emit(p,t)
            print(f"PASS reviewed SPDX graph {p} {t}")
    else:
        require(args.package and args.target and args.output,"emit needs package, target and output")
        args.output.write_bytes(emit(args.package,args.target))


if __name__=="__main__":
    main()
