"""Query public crates.io names/versions against OSV; no code or credentials sent."""
import hashlib
import json
from datetime import datetime, timezone
from pathlib import Path
import sys
import tomllib
import urllib.request

ROOT=Path(__file__).resolve().parents[1]
ENDPOINT="https://api.osv.dev/v1/querybatch"
REGISTRY="registry+https://github.com/rust-lang/crates.io-index"


def require(value,message):
    if not value:
        raise ValueError(message)


def batch(queries):
    request=urllib.request.Request(ENDPOINT,data=json.dumps({"queries":queries}).encode(),
                                   headers={"Content-Type":"application/json"},method="POST")
    with urllib.request.urlopen(request,timeout=20) as response:
        raw=response.read(4*1024*1024+1)
    require(len(raw)<=4*1024*1024,"OSV response exceeds bound")
    return json.loads(raw)


def collect(packages,query=batch):
    """Strict matching and pagination; no empty-result claim on failure."""
    queries=[{"package":{"ecosystem":"crates.io","name":name},"version":version} for name,version in packages]

    def call(requests):
        response=query(requests)
        require(isinstance(response,dict),"invalid OSV response")
        results=response.get("results")
        require(isinstance(results,list) and len(results)==len(requests),"OSV result count mismatch")
        require(all(isinstance(x,dict) for x in results),"invalid OSV result")
        return results

    matches={}
    # Bounded query batches so inputs and output do not grow without bound.
    for offset in range(0,len(queries),100):
        group=queries[offset:offset+100]
        for idx,result in enumerate(call(group)):
            name,version=packages[offset+idx]
            seen=set()
            for _ in range(50):
                vulns=result.get("vulns",[])
                require(isinstance(vulns,list),"malformed OSV vulnerability list")
                for vuln in vulns:
                    require(isinstance(vuln,dict) and isinstance(vuln.get("id"),str) and 0<len(vuln["id"])<=256,"invalid advisory ID")
                    key=(name,version,vuln["id"])
                    matches[key]={"package":name,"version":version,"id":vuln["id"],"modified":vuln.get("modified")}
                token=result.get("next_page_token")
                if token is None:
                    break
                require(isinstance(token,str) and 0<len(token)<=4096 and token not in seen,"bad/repeated OSV page token")
                seen.add(token)
                result=call([{**group[idx],"page_token":token}])[0]
            else:
                raise ValueError("OSV pagination bound exceeded")
    return [matches[key] for key in sorted(matches)]


def main():
    try:
        raw=(ROOT/"Cargo.lock").read_bytes().replace(b"\r\n",b"\n")
        lock=tomllib.loads(raw.decode("utf-8"))
        packages=set()
        for p in lock["package"]:
            if "source" in p:
                require(p["source"]==REGISTRY,"unreviewed dependency source")
                packages.add((p["name"],p["version"]))
        require(bool(packages),"empty dependency inventory")
        packages=sorted(packages)
        matches=collect(packages)
    except (OSError,ValueError,TypeError,RuntimeError,KeyError) as error:
        print(f"OSV check incomplete: {error}",file=sys.stderr)
        return 2
    print(json.dumps({"checked_at_utc":datetime.now(timezone.utc).isoformat(),
                      "canonical_lock_sha256":hashlib.sha256(raw).hexdigest(),
                      "queried_versions":len(packages),"matches":matches},indent=2))
    return 1 if matches else 0


if __name__=="__main__":
    raise SystemExit(main())
