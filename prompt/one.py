import sys; sys.path.insert(0,'.')
import run
sp=open('candidates/c1_rewriter_rules.txt',encoding='utf-8').read()
g=run.refine(sp,"can you fix the bug in my login function?"); print(g)
print(run.judge("can you fix the bug in my login function?",g["output"]))
