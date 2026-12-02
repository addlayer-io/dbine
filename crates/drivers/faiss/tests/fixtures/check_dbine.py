"""Open in Python Faiss the indexes DBine wrote, and compare its searches
with DBine's own answers.

    DBINE_FAISS_OUT=/tmp/x cargo test -p dbine-driver-faiss --test engine write_indexes_for_python_faiss
    python -I check_dbine.py /tmp/x
"""
import json
import os
import sys

import faiss
import numpy as np

out = sys.argv[1]
doc = json.load(open(os.path.join(out, "dbine.json")))
queries = np.array(doc["queries"], dtype="float32")
bqueries = np.array(doc["binary_queries"], dtype="uint8")
bad = 0
for name, e in sorted(doc["indexes"].items()):
    path = os.path.join(out, name + ".faiss")
    if e.get("binary"):
        index = faiss.read_index_binary(path)
        D, I = index.search(bqueries, 5)
    else:
        index = faiss.read_index(path)
        D, I = index.search(queries, 5)
    assert index.ntotal == e["ntotal"], (name, index.ntotal)
    same = 0
    total = 0
    for qi, hits in enumerate(e["hits"]):
        want = [h[0] for h in hits]
        got = [int(i) for i in I[qi] if i >= 0]
        total += len(want)
        same += len(set(want) & set(got))
        for h, d in zip(hits, D[qi]):
            if h[0] in got and abs(h[1] - D[qi][got.index(h[0])]) > 1e-3 * (1 + abs(h[1])):
                print(f"{name}: id {h[0]} score {h[1]} vs Faiss {D[qi][got.index(h[0])]}")
                bad += 1
    status = "ok" if same == total else f"{same}/{total} ids alike"
    if same != total:
        bad += 1
    print(f"{name:28s} {(faiss.downcast_IndexBinary(index) if e.get("binary") else faiss.downcast_index(index)).__class__.__name__:28s} {status}")
print("faiss", faiss.__version__, "problems:", bad)
sys.exit(1 if bad else 0)
