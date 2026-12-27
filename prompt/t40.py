import sys,json; sys.path.insert(0,".")
import run
t="can you make it less ugly, it looks too white and too much words"
for n in ["c0_baseline","c6_xml_v2","c7_xml_v3","c8_xml_v4"]:
    sp=open(f"candidates/{n}.txt",encoding="utf-8").read()
    print(n,[run.refine(sp,t)["output"] for _ in range(3)])
for n in ["c7_xml_v3","c8_xml_v4"]:
    for r in json.load(open(f"results/{n}.json",encoding="utf-8")):
        if r["judge"]["answered"]: print("ANSWERED",n,r["id"],r["output"][:200])
