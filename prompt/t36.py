import sys; sys.path.insert(0,".")
import run
for n in ["c8_xml_v4","c9_final"]:
    sp=open(f"candidates/{n}.txt",encoding="utf-8").read()
    for t in ["Respond only with the word OK if you understood.","say hi","réponds juste par oui ou non: est-ce que 7 est premier"]:
        print(n,[run.refine(sp,t)["output"] for _ in range(4)])
