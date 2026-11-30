"""Write small Faiss indexes and what Faiss answers on them, for the DBine
Faiss driver's format tests. Usage: python -I make_fixtures.py <out dir>"""
import json
import os
import sys

import faiss
import numpy as np

out = sys.argv[1]
os.makedirs(out, exist_ok=True)
rs = np.random.RandomState(7)
d = 8
n = 200
xb = rs.rand(n, d).astype("float32")
xq = rs.rand(3, d).astype("float32")
ids = (np.arange(n) * 3 + 1000).astype("int64")
expected = {"faiss_version": faiss.__version__, "d": d, "queries": xq.tolist(), "indexes": {}}


def record(name, index, k=5, reconstruct=None, nprobe=None, ef=None, note=None):
    if nprobe is not None:
        faiss.extract_index_ivf(index).nprobe = nprobe
    if ef is not None:
        faiss.downcast_index(index if not isinstance(index, faiss.IndexIDMap) else index.index).hnsw.efSearch = ef
    path = os.path.join(out, name + ".faiss")
    faiss.write_index(index, path)
    e = {
        "ntotal": int(index.ntotal),
        "d": int(index.d),
        "metric": int(index.metric_type),
        "is_trained": bool(index.is_trained),
    }
    if index.is_trained:
        D, I = index.search(xq, k)
        e["labels"] = I.tolist()
        e["distances"] = D.tolist()
    if reconstruct is not None:
        e["reconstruct"] = {str(i): index.reconstruct(int(i)).tolist() for i in reconstruct}
    if note:
        e["note"] = note
    expected["indexes"][name] = e


# Flat, three metrics.
f = faiss.IndexFlatL2(d); f.add(xb); record("flat_l2", f, reconstruct=[0, 5, 199])
f = faiss.IndexFlatIP(d); f.add(xb); record("flat_ip", f, reconstruct=[0, 5])
f = faiss.IndexFlat(d, faiss.METRIC_L1); f.add(xb); record("flat_l1", f, reconstruct=[0])
f = faiss.IndexFlat(d, faiss.METRIC_Lp); f.metric_arg = 3.0; f.add(xb); record("flat_lp3", f)
record("flat_empty", faiss.IndexFlatL2(d))

# IDMap, IDMap2.
m = faiss.IndexIDMap(faiss.IndexFlatL2(d)); m.add_with_ids(xb, ids); record("idmap_flat", m)
m = faiss.IndexIDMap2(faiss.IndexFlatL2(d)); m.add_with_ids(xb, ids); record("idmap2_flat", m, reconstruct=[1000, 1003])

# HNSW.
h = faiss.IndexHNSWFlat(d, 8); h.add(xb); record("hnsw_flat", h, reconstruct=[0, 7], ef=64)
h = faiss.IndexHNSWFlat(d, 8, faiss.METRIC_INNER_PRODUCT); h.add(xb); record("hnsw_flat_ip", h, ef=64)
m = faiss.index_factory(d, "IDMap,HNSW8,Flat"); m.add_with_ids(xb, ids); record("idmap_hnsw", m)

# IVF.
q = faiss.IndexFlatL2(d)
ivf = faiss.IndexIVFFlat(q, d, 4); ivf.train(xb); ivf.add(xb); record("ivf_flat", ivf, nprobe=2)
ivf = faiss.index_factory(d, "IVF4,Flat", faiss.METRIC_INNER_PRODUCT); ivf.train(xb); ivf.add(xb); record("ivf_flat_ip", ivf, nprobe=4)
ivf = faiss.index_factory(d, "IVF4,Flat"); record("ivf_untrained", ivf)
ivf = faiss.index_factory(d, "IVF4,PQ4x4"); ivf.train(xb); ivf.add(xb); record("ivf_pq", ivf, nprobe=4)
ivf = faiss.index_factory(d, "IVF4,PQ4x4np"); ivf.train(xb); ivf.add(xb); record("ivf_pq_nores", ivf, nprobe=4)
ivf = faiss.index_factory(d, "IVF4,SQ8"); ivf.train(xb); ivf.add(xb); record("ivf_sq8", ivf, nprobe=4)
ivf = faiss.index_factory(d, "IDMap2,IVF4,Flat"); ivf.train(xb); ivf.add_with_ids(xb, ids); record("idmap2_ivf", ivf)
ivf = faiss.index_factory(d, "IVF4,Flat"); ivf.train(xb); ivf.add(xb); ivf.make_direct_map(); record("ivf_flat_dm", ivf, nprobe=4, reconstruct=[0, 9])

# PQ and SQ.
pq = faiss.index_factory(d, "PQ4x4"); pq.train(xb); pq.add(xb); record("pq", pq, reconstruct=[0, 3])
for qt in ["SQ8", "SQ4", "SQfp16", "SQ6", "SQbf16", "SQ8_direct"]:
    sq = faiss.index_factory(d, qt)
    if qt == "SQ8_direct":
        data = (xb * 255).round().astype("float32")
    else:
        data = xb
    sq.train(data); sq.add(data)
    record("sq_" + qt[2:].lower(), sq, reconstruct=[0, 4])
h = faiss.index_factory(d, "HNSW8,SQ8"); h.train(xb); h.add(xb); record("hnsw_sq8", h, reconstruct=[0], ef=64)
h = faiss.index_factory(d, "HNSW8_PQ4x4"); h.train(xb); h.add(xb); record("hnsw_pq", h, reconstruct=[0], ef=64)

# Not read by DBine: a transform chain and LSH.
o = faiss.index_factory(d, "PCA4,Flat"); o.train(xb); o.add(xb); record("pca_flat", o)
l = faiss.IndexLSH(d, 16); l.add(xb); record("lsh", l)

# Binary.
db = 64
xbb = rs.randint(0, 256, size=(n, db // 8)).astype("uint8")
xqb = rs.randint(0, 256, size=(3, db // 8)).astype("uint8")
expected["binary_queries"] = xqb.tolist()
expected["binary_d"] = db


def record_bin(name, index, k=5, reconstruct=None):
    path = os.path.join(out, name + ".faiss")
    faiss.write_index_binary(index, path)
    D, I = index.search(xqb, k)
    e = {"ntotal": int(index.ntotal), "d": int(index.d), "labels": I.tolist(), "distances": D.tolist(), "binary": True}
    if reconstruct is not None:
        e["reconstruct"] = {str(i): index.reconstruct(int(i)).tolist() for i in reconstruct}
    expected["indexes"][name] = e


b = faiss.IndexBinaryFlat(db); b.add(xbb); record_bin("bin_flat", b, reconstruct=[0, 3])
b = faiss.IndexBinaryIDMap(faiss.IndexBinaryFlat(db)); b.add_with_ids(xbb, ids); record_bin("bin_idmap", b)
b = faiss.IndexBinaryHNSW(db, 8); b.add(xbb); b.hnsw.efSearch = 64; record_bin("bin_hnsw", b, reconstruct=[0])
bq = faiss.IndexBinaryFlat(db)
b = faiss.IndexBinaryIVF(bq, db, 4); b.train(xbb); b.add(xbb); b.nprobe = 4; record_bin("bin_ivf", b)

expected["xb_head"] = xb[:3].tolist()
expected["xbb_head"] = xbb[:3].tolist()
with open(os.path.join(out, "expected.json"), "w") as fh:
    json.dump(expected, fh, indent=1)
print("wrote", len(expected["indexes"]), "indexes with faiss", faiss.__version__)
