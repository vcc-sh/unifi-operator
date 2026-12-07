#!/usr/bin/env python3
"""Check that the rendered chart's dashboard ConfigMap holds valid Grafana dashboard JSON.

Usage: check-dashboard.py <rendered manifests yaml>
"""
import json
import sys

import yaml

[path] = sys.argv[1:]
with open(path) as f:
    docs = [d for d in yaml.safe_load_all(f) if d]
configmaps = [
    d for d in docs if d["kind"] == "ConfigMap" and "unifi-operator.json" in d.get("data", {})
]
if len(configmaps) != 1:
    sys.exit(f"expected one dashboard ConfigMap, found {len(configmaps)}")
dashboard = json.loads(configmaps[0]["data"]["unifi-operator.json"])
if not isinstance(dashboard, dict):
    sys.exit("dashboard JSON is not an object")
for key in ("uid", "title", "panels"):
    if key not in dashboard:
        sys.exit(f"dashboard JSON lacks {key!r}")
print(f"dashboard ok: {dashboard['title']!r}, {len(dashboard['panels'])} panels")
