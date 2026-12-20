import math

FIELDS=frozenset(("Pss","Rss","Pss_Anon","Pss_File","Pss_Shmem","Private_Dirty"))

KINDS=frozenset(("executable","brk_heap","main_stack","anonymous","shared_buffer_mappings",
                 "llvm_library","graphics_driver","font_files","other_libraries","other"))

SHAPE=frozenset(("rw_kib","pss_kib","dirty_kib","guard_pss_kib"))

def numbers(x,keys,signed=False):
    assert isinstance(x,dict) and set(x)==set(keys)
    assert all(type(v) is int and (signed or v>=0) for v in x.values())
    return x

def finite(x):
    assert type(x) in (float,int) and math.isfinite(x) and x>=0
    return x

def boolean(x):
    assert type(x) is bool
    return x

def snapshot(x):
    snap={k:numbers(x[k],FIELDS) for k in ("tree","tree_after")}
    groups=x["by_kind"]
    assert isinstance(groups,dict) and set(groups)<=KINDS
    snap["by_kind"]={k:numbers(v,("rss_kib","pss_kib")) for k,v in groups.items()}
    snap["shapes"]=[numbers(a,SHAPE) for a in x["shapes"]]
    snap["shape_total_kib"]=numbers(x["shape_total_kib"],SHAPE)
    assert all(snap["shape_total_kib"][k]==sum(r[k] for r in snap["shapes"]) for k in SHAPE)
    for k in ("shape_count","members","cpu_usec","sampled_pss_kib","sampled_rss_kib"):
        assert type(x[k]) is int and x[k]>=0
        snap[k]=x[k]
    assert snap["shape_count"]==len(snap["shapes"])
    assert type(x["drift_kib"]) is int and x["drift_kib"]==x["tree_after"]["Pss"]-x["tree"]["Pss"]
    snap["drift_kib"]=x["drift_kib"]
    snap["complete_bracket"]=boolean(x["complete_bracket"])
    assert snap["complete_bracket"]==(max(abs(x["tree_after"][k]-x["tree"][k]) for k in FIELDS)<=64)
    snap["bracket_ms"]=finite(x["bracket_ms"])
    if "since_hidden_s" in x:
        snap["since_hidden_s"]=finite(x["since_hidden_s"])
    return snap
