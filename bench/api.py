"""Times real API requests on two deployments of the same app, one with the pure-PHP middleware and
one with the extension, and charts them (api.svg, api.md, api.json in the output directory).

Usage: API_TOKEN=... python3 bench/api.py [out dir]

Environment:
  API_TOKEN   bearer token for both APIs (required)
  PHP_API     base URL of the deployment on the pure-PHP middleware (default: https://api.c1st.com/api)
  RUST_API    base URL of the deployment on the extension (default: https://staging-api.c1st.com/api)
  ROUNDS      rounds over every endpoint (default: 15)

Only GET requests. Both hosts are asked in turn, alternating which goes first, at about 50
requests a minute each to stay under the API's rate limit, and a 429 waits a minute. The time
of a request is its time to first byte on a kept-alive connection, so it holds the server's
time and one network round trip, not connection setup.

These are whole requests: framework, authentication, database and the servers' own speed, of
which request validation is a small part. The "No route" case runs Laravel without the
middleware (a 404 outside every route), so it shows how far the servers differ by themselves.
"""
import http.client
import json
import os
import statistics
import subprocess
import sys
import time
from datetime import date
from urllib.parse import urlsplit

TOKEN = os.environ.get("API_TOKEN") or sys.exit("Set API_TOKEN to a token for both APIs")
HOSTS = {
    "baseline": os.environ.get("PHP_API", "https://api.c1st.com/api"),
    "extension": os.environ.get("RUST_API", "https://staging-api.c1st.com/api"),
}
ROUNDS = int(os.environ.get("ROUNDS", "15"))
OUT = sys.argv[1] if len(sys.argv) > 1 else "bench/results"
NO_ROUTE = "No route (Laravel without the middleware)"
CASES = {
    NO_ROUTE: "/__no_such_route__",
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

connections = {}


def get(impl, path):
    """Milliseconds to the first byte of GET path on impl's host, and the status."""
    url = urlsplit(HOSTS[impl])
    for attempt in range(4):
        connection = connections.get(impl) or http.client.HTTPSConnection(url.netloc, timeout=30)
        connections[impl] = connection
        try:
            start = time.perf_counter()
            connection.request("GET", url.path + path, headers={
                "Authorization": "Bearer " + TOKEN, "Accept": "application/json"})
            response = connection.getresponse()
            elapsed = (time.perf_counter() - start) * 1000
            body = response.read()
        except (http.client.HTTPException, OSError):
            connection.close()
            connections.pop(impl)
            continue
        if response.status == 429:
            print("Rate limited: waiting a minute", file=sys.stderr)
            time.sleep(60)
            continue
        return elapsed, response.status, body
    sys.exit(f"GET {path} on {HOSTS[impl]} failed")


def first_id(path, key):
    _, status, body = get("baseline", path)
    items = json.loads(body)
    items = items if isinstance(items, list) else next(v for v in items.values() if isinstance(v, list))
    return items[0][key]


CASES["GET /customers/{customerId}"] = f"/customers/{first_id('/customers', 'id')}"
CASES["GET /products/{productId}"] = f"/products/{first_id('/products', 'id')}"

for impl in HOSTS:  # warm up the connections and the servers
    for path in CASES.values():
        get(impl, path)
        time.sleep(0.6)

times = {case: {impl: [] for impl in HOSTS} for case in CASES}
for round_ in range(ROUNDS):
    order = list(HOSTS) if round_ % 2 == 0 else list(HOSTS)[::-1]
    for case, path in CASES.items():
        for impl in order:
            elapsed, status, _ = get(impl, path)
            expected = 404 if case == NO_ROUTE else 200
            if status != expected:
                sys.exit(f"GET {path} on {HOSTS[impl]}: status {status}, expected {expected}")
            times[case][impl].append(elapsed)
        time.sleep(1.2)
    print(f"Round {round_ + 1} of {ROUNDS}", file=sys.stderr)

os.makedirs(OUT, exist_ok=True)
raw = f"{OUT}/api.jsonl"
with open(raw, "w") as f:
    hosts = {impl: urlsplit(url).netloc for impl, url in HOSTS.items()}
    f.write(json.dumps({"meta": {
        "name": "api",
        "title": "Customers 1st API: time per request, staging vs production, lower is better",
        "subtitle": "Same database, GET requests from one client, time to first byte",
        "baseline": f"Production, PHP middleware ({hosts['baseline']})",
        "extension": f"Staging, Rust extension ({hosts['extension']})",
        "scale": "linear",
        "heading": "Median time per request on the live APIs, to first byte, including one network round "
                   "trip. Whole requests: framework, authentication, database and the servers themselves, "
                   f"of which request validation is a small part. \"{NO_ROUTE}\" runs Laravel without the "
                   "middleware, so it shows how far the two servers differ by themselves.",
    }}) + "\n")
    for case, by_impl in times.items():
        for impl, samples in by_impl.items():
            f.write(json.dumps({"impl": impl, "case": case, "median_us": round(statistics.median(samples) * 1000, 1),
                                "mean_us": round(statistics.mean(samples) * 1000, 1), "samples": len(samples)}) + "\n")

note = f"{ROUNDS} rounds, {date.today().isoformat()}"
subprocess.run([sys.executable, os.path.join(os.path.dirname(__file__), "chart.py"), raw, OUT, note], check=True)
print(f"Wrote {OUT}/api.svg, {OUT}/api.md and {OUT}/api.json")
