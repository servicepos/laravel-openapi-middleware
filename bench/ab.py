"""A/B test of the middleware on one server: run it once with version 2 (pure PHP) deployed and once
with version 3 (the extension), and it compares the two from what the server reports itself.

Usage: API_TOKEN=... python3 bench/ab.py [out dir]

Environment:
  API_TOKEN   bearer token for the API (required)
  AB_API      base URL of the API (default: https://staging-api.c1st.com/api)
  ROUNDS      rounds over every endpoint (default: 15)

The app reports, outside production and on staging, a Server-Timing header from its OpenAPIValidatorFactory:

  openapi;dur=<ms>;desc="v<version>", openapi-init;dur=<ms>,
  openapi-worker;desc="pid=<pid> anon=<kB> file=<kB>"

openapi is the middleware's own time (request validation, without the controller), openapi-init the
time to build it, and openapi-worker the PHP-FPM worker that answered, with its private (RssAnon)
and file-backed (RssFile, shared) resident memory. Both are measured on the server, so network
and the rest of the request do not blur them, and both versions run on the same machine.

Each run saves its samples as ab-v<version>.jsonl in the output directory. Once both versions
have been run, it writes ab.svg, ab.md and ab.json comparing them.
"""
import http.client
import json
import os
import re
import statistics
import subprocess
import sys
import time
from datetime import date
from urllib.parse import urlsplit

TOKEN = os.environ.get("API_TOKEN") or sys.exit("Set API_TOKEN to a token for the API")
API = urlsplit(os.environ.get("AB_API", "https://staging-api.c1st.com/api"))
ROUNDS = int(os.environ.get("ROUNDS", "15"))
OUT = sys.argv[1] if len(sys.argv) > 1 else "bench/results"
CASES = {
    "GET /users": "/users",
    "GET /customers": "/customers",
    "GET /customers/{customerId}": None,  # filled from the first customer
    "GET /products": "/products",
    "GET /products/{productId}": None,
    "GET /tickets": "/tickets",
    "GET /paymenttypes": "/paymenttypes",
    "GET /settings": "/settings",
    "GET /giftcards": "/giftcards",
    "GET /suppliers": "/suppliers",
}
INIT = "Building the middleware"
connection = None


def get(path):
    """GET path: the status, the body and the parsed Server-Timing header."""
    global connection
    for attempt in range(4):
        connection = connection or http.client.HTTPSConnection(API.netloc, timeout=30)
        try:
            connection.request("GET", API.path + path, headers={
                "Authorization": "Bearer " + TOKEN, "Accept": "application/json"})
            response = connection.getresponse()
            body = response.read()
        except (http.client.HTTPException, OSError):
            connection.close()
            connection = None
            continue
        if response.status == 429:
            print("Rate limited: waiting a minute", file=sys.stderr)
            time.sleep(60)
            continue
        return response.status, body, timing(response.getheader("Server-Timing") or "")
    sys.exit(f"GET {path} failed")


def timing(header):
    """{"openapi": {"dur": ..., "desc": ...}, ...} from a Server-Timing header."""
    metrics = {}
    for metric in header.split(","):
        name, *params = [p.strip() for p in metric.split(";")]
        metrics[name] = {k: v.strip('"') for k, _, v in (p.partition("=") for p in params)}
    return metrics


def first_id(path, key):
    _, body, _ = get(path)
    items = json.loads(body)
    items = items if isinstance(items, list) else next(v for v in items.values() if isinstance(v, list))
    return items[0][key]


def run():
    CASES["GET /customers/{customerId}"] = f"/customers/{first_id('/customers', 'id')}"
    CASES["GET /products/{productId}"] = f"/products/{first_id('/products', 'id')}"
    samples = []
    version = None
    for round_ in range(-1, ROUNDS):  # the first round warms the workers up and is not kept
        for case, path in CASES.items():
            status, _, metrics = get(path)
            if status != 200:
                sys.exit(f"GET {path}: status {status}")
            if "openapi" not in metrics:
                sys.exit(f"GET {path}: no openapi Server-Timing (is this app's OpenAPIValidatorFactory deployed?)")
            version = metrics["openapi"]["desc"]
            worker = dict(re.findall(r"(\w+)=(\d+)", metrics["openapi-worker"]["desc"]))
            if round_ >= 0:
                samples.append({
                    "case": case,
                    "validation_ms": float(metrics["openapi"]["dur"]),
                    "init_ms": float(metrics["openapi-init"]["dur"]),
                    "pid": int(worker["pid"]),
                    "anon_kb": int(worker["anon"]),
                    "file_kb": int(worker["file"]),
                })
            time.sleep(1.2)
        print(f"Round {round_ + 1} of {ROUNDS} ({version})", file=sys.stderr)
    os.makedirs(OUT, exist_ok=True)
    with open(f"{OUT}/ab-{version}.jsonl", "w") as f:
        f.write(json.dumps({"host": API.netloc, "version": version, "date": date.today().isoformat()}) + "\n")
        for sample in samples:
            f.write(json.dumps(sample) + "\n")
    print(f"Saved {len(samples)} samples of {version} to {OUT}/ab-{version}.jsonl")


def load(version):
    path = f"{OUT}/ab-{version}.jsonl"
    if not os.path.exists(path):
        return None
    with open(path) as f:
        header, *samples = (json.loads(line) for line in f)
    return header, samples


def memory(samples):
    """Per worker, the memory it last reported: (workers, median private MB, median shared MB)."""
    last = {}
    for sample in samples:
        last[sample["pid"]] = sample
    return (len(last), statistics.median(s["anon_kb"] for s in last.values()) / 1024,
            statistics.median(s["file_kb"] for s in last.values()) / 1024)


def report():
    runs = {"baseline": load("v2"), "extension": load("v3")}
    if not all(runs.values()):
        missing = " and ".join(v for impl, v in (("baseline", "v2"), ("extension", "v3")) if not runs[impl])
        print(f"Run it again with {missing} deployed to compare the two")
        return
    raw = f"{OUT}/ab.jsonl"
    with open(raw, "w") as f:
        host = runs["extension"][0]["host"]
        f.write(json.dumps({"meta": {
            "name": "ab",
            "title": "Request validation on one server: version 2 against version 3, lower is better",
            "subtitle": f"{host}, the middleware's own time as the server measures it, GET requests",
            "baseline": "Version 2, PHP (opis/json-schema)",
            "extension": "Version 3, Rust extension",
            "heading": "Median time the middleware takes per request on the server, without the controller and "
                       f"the network, as it reports in its Server-Timing header. \"{INIT}\" is the time to "
                       "construct it, part of every request under PHP-FPM.",
        }}) + "\n")
        for impl, (_, samples) in runs.items():
            for case in [*CASES, INIT]:
                key = "init_ms" if case == INIT else "validation_ms"
                values = [s[key] * 1000 for s in samples if case == INIT or s["case"] == case]
                f.write(json.dumps({"impl": impl, "case": case, "median_us": round(statistics.median(values), 1),
                                    "mean_us": round(statistics.mean(values), 1), "samples": len(values)}) + "\n")
    dates = ", ".join(f"{h['version']} {h['date']}" for h, _ in runs.values())
    subprocess.run([sys.executable, os.path.join(os.path.dirname(__file__), "chart.py"), raw, OUT,
                    f"{ROUNDS} rounds; {dates}"], check=True)

    rows = ["", "## Memory per PHP-FPM worker", "",
            "Each worker's resident memory at the last request it answered: private memory (RssAnon) is "
            "its own, file-backed memory (RssFile) is shared with the other workers through the page cache.",
            "", "| Version | Workers seen | Private (median) | File-backed, shared (median) |", "|---|---:|---:|---:|"]
    for impl, label in (("baseline", "Version 2, PHP"), ("extension", "Version 3, Rust extension")):
        workers, anon, file = memory(runs[impl][1])
        rows.append(f"| {label} | {workers} | {anon:.1f} MB | {file:.1f} MB |")
    with open(f"{OUT}/ab.md", "a") as f:
        f.write("\n".join(rows) + "\n")
    print("\n".join(rows))
    print(f"Wrote {OUT}/ab.svg, {OUT}/ab.md and {OUT}/ab.json")


if __name__ == "__main__":
    run()
    report()
