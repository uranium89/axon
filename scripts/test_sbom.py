import json
import unittest
from unittest.mock import patch
import sbom


class SBOMTests(unittest.TestCase):
    def test_locked_snapshot_and_real_evidence(self):
        lock,evidence,lh,eh=sbom.inputs()
        snap=sbom.read_snapshot(lh,eh)
        self.assertEqual(len(snap["graphs"]),5)
        self.assertEqual(len(evidence),sum(bool(p.get("source")) for p in lock.values()))
        with self.assertRaisesRegex(ValueError,"stale"):
            sbom.read_snapshot("0"*64,eh)

    def test_tree_depth_identity_and_inventory(self):
        root,nodes,edges=sbom.parse_tree("0axon-cli v0.0.0 (/private/path)\n1demo v1.0.0\n1demo v2.0.0\n2demo v1.0.0","axon-cli")
        self.assertEqual(root,("axon-cli","0.0.0"))
        self.assertEqual(len(nodes),3)
        self.assertEqual(len(edges),3)
        lock={root: {"name":root[0],"version":root[1]}}
        evidence={}
        for key in nodes-{root}:
            lock[key]={"source":sbom.REGISTRY}
            evidence[key]={"evidence":"archive","spdx":"MIT","sha256":"a"*64}
        inv=sbom.inventory(root,nodes,edges,lock,evidence)
        self.assertEqual(len(inv["packages"]),3)
        ids={p["SPDXID"] for p in inv["packages"]}
        self.assertEqual(len(ids),3)
        self.assertNotIn("/private/path",json.dumps(inv))
        self.assertTrue(all(r["relatedSpdxElement"] in ids for r in inv["relationships"]))
        with self.assertRaisesRegex(ValueError,"depth"):
            sbom.parse_tree("0axon-cli v0.0.0\n2demo v1.0.0","axon-cli")
        with self.assertRaisesRegex(ValueError,"dangling"):
            sbom.inventory(root,nodes,edges|{(root,("absent","1"))},lock,evidence)
        evidence[("demo","1.0.0")]["evidence"]="manifest-only"
        with self.assertRaisesRegex(ValueError,"archive evidence"):
            sbom.inventory(root,nodes,edges,lock,evidence)

    def test_graph_changed_rejected_and_output_deterministic(self):
        record={"package":"axon-cli","target":"x86_64-unknown-linux-gnu","packages":1,"dependency_edges":0,"sha256":"a"*64}
        inv={"packages":[],"relationships":[],"documentDescribes":[]}
        with patch.object(sbom,"inputs",return_value=({},{},"b"*64,"c"*64)), \
             patch.object(sbom,"read_snapshot",return_value={"graphs":[record],"created":"2026-12-27T09:00:00Z"}), \
             patch.object(sbom,"build_graph",return_value=(record,inv)):
            a=sbom.emit("axon-cli",record["target"],"b"*64)
            self.assertEqual(a,sbom.emit("axon-cli",record["target"]))
            self.assertEqual(json.loads(a)["spdxVersion"],"SPDX-2.3")
            with self.assertRaisesRegex(ValueError,"differs"):
                sbom.emit("axon-cli",record["target"],"d"*64)
            with patch.object(sbom,"build_graph",return_value=({**record,"sha256":"f"*64},inv)):
                with self.assertRaisesRegex(ValueError,"stale reviewed"):
                    sbom.emit("axon-cli",record["target"])
