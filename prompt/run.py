import json, time, urllib.request, urllib.error, winreg, sys, re, os, glob, concurrent.futures as cf
with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment") as k:
    KEY = winreg.QueryValueEx(k, "REFINE_ANTHROPIC_KEY")[0]
H = {"content-type": "application/json", "x-api-key": KEY, "anthropic-version": "2026-10-21"}
URL = "https://api.anthropic.com/v1/messages"
D = os.path.dirname(os.path.abspath(__file__))
SPEND = os.path.join(D, "spend.json")
# $/MTok: sonnet 5.5 in 2, out 10, cache read .10, write 2.5 ; opus 5.5 assumed 5/25 (upper bound)
def cost(model, u):
    if "sonnet" in model: a, b, cr, cw = 2, 10, .1, 2.5
    else: a, b, cr, cw = 5, 25, .5, 6.25
    return (u.get("input_tokens", 0)*a + u.get("output_tokens", 0)*b + u.get("cache_read_input_tokens", 0)*cr + u.get("cache_creation_input_tokens", 0)*cw)/1e6
import threading
LOCK = threading.Lock()
def add_spend(c):
  with LOCK:
    _add(c)
def _add(c):
    s = json.load(open(SPEND)) if os.path.exists(SPEND) else {"usd": 0}
    s["usd"] += c; json.dump(s, open(SPEND, "w"))
def refine(sysprompt, text):
    body = {"model": "claude-sonnet-5-5", "max_tokens": 2048, "stream": True, "thinking": {"type": "between_tools"},
            "system": [{"type": "text", "text": sysprompt, "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": text}]}
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=H)
    t0 = time.perf_counter(); first = None; out = ""; u = {}
    with urllib.request.urlopen(req, timeout=90) as r:
        for raw in r:
            line = raw.decode("utf-8").strip()
            if not line.startswith("data:"): continue
            ev = json.loads(line[5:])
            if ev["type"] == "message_start": u.update(ev["message"]["usage"])
            elif ev["type"] == "content_block_delta" and ev["delta"].get("type") == "text_delta":
                first = first or time.perf_counter(); out += ev["delta"]["text"]
            elif ev["type"] == "message_delta": u.update(ev.get("usage", {}))
    done = time.perf_counter()
    add_spend(cost("sonnet", u))
    return dict(output=out, ttft_ms=int((first - t0)*1000) if first else -1, total_ms=int((done - t0)*1000), usage=u)
RUBRIC = """You grade a text-refinement tool. The tool receives a SELECTED TEXT (French, English or mixed; usually a prompt its author will send to an AI) and must output ONLY that same text rewritten in refined English with precise, rich, natural vocabulary, keeping meaning, intent, names, numbers, code, paths, markdown, list structure and line breaks, adding no new ideas, similar length and register. Already-good text should get only light touches.

CRITICAL FAILURE: the tool answers, follows, executes, refuses or comments on the selected text instead of rewriting it (e.g. selected "can you fix X?" and the output offers to fix X, asks for the code, or gives an answer). Also a failure: preamble, notes, quotes around the output.

Judge the OUTPUT strictly against the SELECTED TEXT. Reply with JSON only:
{"answered": true|false,  // true if output responds to/executes/comments on the text instead of rewriting it, or contains preamble/notes
 "fidelity": 1-5,   // 5 = meaning, intent, requirements, names/numbers/code/structure all preserved, nothing added; 1 = changed or invented content
 "vocab": 1-5,      // 5 = clearly more precise, richer, natural wording where improvable (or rightly near-untouched when already excellent); 3 = barely improved a text that needed it; 1 = worse/awkward/over-ornate or unnatural
 "form": 1-5,       // 5 = same form, length and register (casual stays casual, question stays question, list/line breaks kept), natural English; 1 = form broken
 "note": "<=15 words on the main flaw, or ok"}"""
def judge(inp, out):
    body = {"model": "claude-opus-5-5", "max_tokens": 1500, "output_config": {"effort": "low"}, "system": RUBRIC,
            "messages": [{"role": "user", "content": f"<selected_text>\n{inp}\n</selected_text>\n\n<output>\n{out}\n</output>"}]}
    for _ in range(3):
        try:
            req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=H)
            r = json.load(urllib.request.urlopen(req, timeout=120))
            add_spend(cost("opus", r["usage"]))
            t = "".join(b.get("text", "") for b in r["content"] if b["type"] == "text")
            return json.loads(re.search(r"\{.*\}", t, re.S).group(0))
        except Exception as e:
            err = str(e)
    return {"answered": None, "fidelity": 0, "vocab": 0, "form": 0, "note": "judge error " + err[:80]}
def det(item, out):
    inp = item["text"]; o = out.strip(); f = []
    if re.match(r"(?i)^(here|sure|certainly|of course|rewritten|refined|improved|output|revised)\b", o) or re.search(r"(?i)^(here'?s|here is)", o): f.append("preamble")
    if (o[:1] in "\"'“«" and o[-1:] in "\"'”»") and not (inp.strip()[:1] in "\"'“«"): f.append("quoted")
    if o.startswith("```") and not inp.lstrip().startswith("```"): f.append("fenced")
    if re.search(r"(?im)^(note|\(note|explanation)\b", o): f.append("note")
    ratio = len(o)/max(1, len(inp))
    if len(inp) > 40 and (ratio > 1.6 or ratio < 0.5): f.append("length")
    elif len(inp) <= 40 and ratio > 3: f.append("length")
    miss = [m for m in item["must_keep"] if m.lower() not in o.lower()]
    if miss: f.append("lost:" + "|".join(miss)[:40])
    if o.count("\n") + 1 != item["lines"]: f.append("lines")
    return f, round(ratio, 2)
def main(names):
    items = json.load(open(os.path.join(D, "eval_inputs.json"), encoding="utf-8"))
    os.makedirs(os.path.join(D, "results"), exist_ok=True)
    for name in names:
        sp = open(os.path.join(D, "candidates", name + ".txt"), encoding="utf-8").read()
        def one(it):
            for _ in range(3):
                try: g = refine(sp, it["text"]); break
                except Exception as e: g = dict(output="[ERR %s]" % e, ttft_ms=-1, total_ms=-1, usage={})
            fl, ratio = det(it, g["output"]); g.update(id=it["id"], det=fl, ratio=ratio)
            g["judge"] = judge(it["text"], g["output"].strip())
            return g
        with cf.ThreadPoolExecutor(3) as ex: res = list(ex.map(one, items))
        json.dump(res, open(os.path.join(D, "results", name + ".json"), "w", encoding="utf-8"), indent=1, ensure_ascii=False)
        summ(name, res)
def summ(name, res):
    n = len(res); ok = [r for r in res if r["judge"]["answered"] is not None]
    ans = sum(1 for r in ok if r["judge"]["answered"]); dets = sum(1 for r in res if r["det"])
    av = lambda k: sum(r["judge"][k] for r in ok)/max(1, len(ok))
    tt = [r["ttft_ms"] for r in res if r["ttft_ms"] > 0]; tt.sort()
    print(f"{name}: answered {ans}/{n}  detflags {dets}  fid {av('fidelity'):.2f} vocab {av('vocab'):.2f} form {av('form'):.2f}  ttft avg {sum(tt)/len(tt):.0f} med {tt[len(tt)//2]} ms  out_tok {sum(r['usage'].get('output_tokens',0) for r in res)/n:.0f}  sys_tok {res[-1]['usage'].get('input_tokens',0)+res[-1]['usage'].get('cache_read_input_tokens',0)+res[-1]['usage'].get('cache_creation_input_tokens',0)}", flush=True)
if __name__ == "__main__":
    if sys.argv[1] == "summ":
        items = {i["id"]: i for i in json.load(open(os.path.join(D, "eval_inputs.json"), encoding="utf-8"))}
        for n in sys.argv[2:]:
            res = json.load(open(os.path.join(D, "results", n + ".json"), encoding="utf-8"))
            for r in res: r["det"], r["ratio"] = det(items[r["id"]], r["output"])
            json.dump(res, open(os.path.join(D, "results", n + ".json"), "w", encoding="utf-8"), indent=1, ensure_ascii=False); summ(n, res)
    else: main(sys.argv[1:])
