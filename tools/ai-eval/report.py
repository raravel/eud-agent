import json
from html import escape

LABEL = {"passed": "통과", "failed": "실패", "not_run": "미실행", "error": "실행 오류",
         "unsupported": "미지원", "timeout": "시간 초과"}


def summary(rows, kind):
    runs = [row[kind] for row in rows if row[kind]["status"] != "not_run"]
    passed = sum(r["status"] == "passed" for r in runs)
    failed = sum(r["status"] == "failed" for r in runs)
    return dict(attempted=len(runs), passed=passed, failed=failed, ungraded=len(runs)-passed-failed,
                notRun=len(rows)-len(runs), passRate=passed/(passed+failed) if passed+failed else None,
                elapsedMs=sum(r["elapsedMs"] for r in runs))


def status(record):
    s = record["status"]
    return f'<span class="{escape(s)}">{LABEL[s]}</span>'


def details(r):
    if r["status"] == "not_run":
        return ""
    data = [f'{r["elapsedMs"]/1000:.1f}초']
    if "target" in r:
        data.append(f'DAT {r["observed"]} / 목표 {r["expected"]}')
    for key, name in [("preserved", "보존"), ("build", "빌드")]:
        if key in r:
            data.append(name + (" ✓" if r[key] else " 실패"))
    if r.get("runtime"):
        data.append(f'{r["runtime"]} · 검사 {r["checks"]}건')
    agent = r.get("agent")
    if agent:
        data.append(f'모델 작업 {agent["durationMs"]/1000:.1f}초')
        if agent.get("tokens") is not None:
            data.append(f'{agent["tokens"]:,} 토큰')
        if agent.get("tools") is not None:
            data.append(f'MCP {len(agent["tools"])}회 · 오류 {sum(c["error"] for c in agent["tools"])}회')
        if not agent["completed"]:
            data.append(agent["outcome"])
    return "<small>" + escape(" · ".join(data)) + "</small>"


def render(doc):
    ref, live = doc["reference"], doc["live"]
    model = escape(doc["model"] or "모델 호출 없음")
    rows = []
    for c in sorted(doc["cases"], key=lambda c: c["live"]["status"] == "not_run"):
        rows.append(f'<tr><td>{escape(c["group"])}<small>{escape(c["id"])}</small></td>'
                    f'<td>{escape(c["prompt"])}</td>'
                    f'<td>{status(c["reference"])}{details(c["reference"])}</td>'
                    f'<td>{status(c["live"])}{details(c["live"])}</td></tr>')
    comparison = ""
    if doc.get("baseline"):
        prior = doc["baseline"]
        comparison = (f'<p>이전 실전 · {escape(prior["id"])} · {escape(prior["model"])} · '
                      f'{escape(prior["date"])} · {status(prior["result"])}{details(prior["result"])}</p>')
    return f"""<!doctype html><html lang="ko"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>EUD 에이전트 평가 · {model}</title>
<style>
*{{box-sizing:border-box}}body{{background:#f6f7fb;color:#142e42;font:15px/1.6 'Malgun Gothic',sans-serif;margin:auto;max-width:1250px;padding:4vw}}
h1{{letter-spacing:-.05em}}header{{color:#326576;font-weight:bold}}section{{display:flex;gap:1rem;flex-wrap:wrap}}
article{{flex:1 1 180px;padding:1rem;background:#143346;color:white;border-radius:10px}}
strong{{font-size:1.6rem;display:block}}div{{overflow:auto}}table{{border-collapse:collapse;width:100%;min-width:850px;background:white}}
th,td{{text-align:left;padding:14px;border-bottom:1px solid #dae2eb;vertical-align:top}}th{{background:#e1ebf0}}
td:first-child{{width:17%}}td:nth-child(2){{width:37%}}small{{display:block;color:#52667c}}
span{{color:#a03521;font-weight:bold}}.passed{{color:#087454}}.not_run{{color:#637585;font-weight:normal}}
footer,p{{color:#52667c}}@media print{{body{{padding:0;font-size:11px}}table{{min-width:0}}tr{{break-inside:avoid}}}}
</style><header>EUD AGENT &nbsp; / &nbsp; 평가 보고서 · {escape(doc["date"])}</header>
<h1>{model}</h1><section>
<article>오프라인 기준 답안 통과<strong>{ref["passed"]} / {ref["attempted"]}</strong></article>
<article>실전 통과 / 시도<strong>{live["passed"]} / {live["attempted"]}</strong></article>
<article>실전 미실행<strong>{live["notRun"]}건</strong></article>
<article>실전 판정 보류<strong>{live["ungraded"]}건</strong></article></section>
<p>기준 답안은 채점기 검증에만 사용합니다. 실전 성공률은 통과와 실패만 집계합니다. 미지원·시간 초과·실행 오류는 판정을 보류합니다.</p>
{comparison}<div><table><thead><tr><th>영역 / ID</th><th>사용자 요청</th><th>오프라인 기준 답안</th><th>실전 평가</th></tr></thead><tbody>
{''.join(rows)}</tbody></table></div>
<footer>마린 체력은 DAT 원시값을 256으로 나눕니다. 20,480은 체력 80입니다. 실행 검사는 에뮬레이터 기준입니다.
비용과 내부 재시도 횟수는 확정할 수 없으면 집계하지 않습니다. 과제 버전 {doc["suite"][:12]}</footer></html>"""


def save(output, name, doc):
    output.mkdir(parents=True, exist_ok=True)
    for kind in ["reference", "live"]:
        doc[kind] = summary(doc["cases"], kind)
    html = render(doc)
    (output / f"{name}.json").write_text(json.dumps(doc, indent=2, ensure_ascii=False), encoding="utf-8")
    (output / f"{name}.html").write_text(html, encoding="utf-8")
    print(output / f"{name}.html")
