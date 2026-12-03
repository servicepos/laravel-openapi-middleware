"""Builds a benchmark scenario for every operation of an OpenAPI spec: a request and a response
generated from its schemas. Operations whose generated data a middleware rejects are left out
later, by bench.php's check mode.

Usage: python3 scenarios.py <spec.json> <out.json>
"""
import json, re, sys

spec = json.load(open(sys.argv[1]))
PATTERNS = {
    r"^\d{4}-\d{2}-\d{2}[T ]?\d{2}:\d{2}:\d{2}": "2026-12-03 10:00:00",
    r"^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])$": "2026-12-03",
    r"^(product|customerarticle)$": "product",
    r"^customfield[1-4]$": "customfield1",
    r"^#[0-9a-fA-F]{6}$": "#a1b2c3",
}


def deref(node, seen=()):
    while isinstance(node, dict) and "$ref" in node:
        ref = node["$ref"]
        if ref in seen:
            return {}
        seen = seen + (ref,)
        target = spec
        for key in ref[2:].split("/"):
            target = target[key.replace("~1", "/").replace("~0", "~")]
        node = {**target, **{k: v for k, v in node.items() if k != "$ref"}}
    return node


def sample(schema, depth=0, list_len=2, seen=()):
    schema = deref(schema)
    if depth > 8:
        return None
    if "example" in schema and not isinstance(schema["example"], (dict, list)):
        candidate = schema["example"]
        if "enum" not in schema or candidate in schema["enum"]:
            if schema.get("type") != "string" or isinstance(candidate, str):
                return candidate
    if "enum" in schema:
        return next((v for v in schema["enum"] if v is not None), schema["enum"][0])
    for key in ("oneOf", "anyOf"):
        if key in schema:
            return sample(schema[key][0], depth + 1, list_len)
    if "allOf" in schema:
        out = {}
        for part in schema["allOf"]:
            value = sample(part, depth + 1, list_len)
            if isinstance(value, dict):
                out.update(value)
        return out
    ty = schema.get("type")
    if isinstance(ty, list):
        ty = next(t for t in ty if t != "null")
    if ty is None:
        ty = "object" if "properties" in schema else "string"
    if ty == "object":
        return {name: sample(prop, depth + 1, list_len) for name, prop in schema.get("properties", {}).items()}
    if ty == "array":
        return [sample(schema.get("items", {}), depth + 1, list_len) for _ in range(list_len)]
    if ty == "integer":
        return max(int(schema.get("minimum", 1)), 1) if "maximum" not in schema or schema["maximum"] >= 1 else int(schema["maximum"])
    if ty == "number":
        return max(float(schema.get("minimum", 1.5)), 1.5)
    if ty == "boolean":
        return True
    fmt = schema.get("format")
    if fmt == "date-time":
        return "2026-12-03T10:00:00+00:00"
    if fmt == "date":
        return "2026-12-03"
    if fmt == "email":
        return "jane@example.com"
    if "pattern" in schema:
        return PATTERNS.get(schema["pattern"], "x")
    return "abc"


def as_param(value):
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, list):
        return ",".join(as_param(v) for v in value)
    return str(value)


scenarios = []
for path, item in spec["paths"].items():
    shared = item.get("parameters", [])
    for method, op in item.items():
        if method not in ("get", "post", "put", "patch", "delete"):
            continue
        uri, query, headers = path, {}, {}
        for param in [deref(p) for p in shared + op.get("parameters", [])]:
            if param["in"] != "path" and not param.get("required"):
                continue
            value = as_param(sample(param.get("schema", {})))
            if param["in"] == "path":
                uri = uri.replace("{" + param["name"] + "}", value)
            elif param["in"] == "query":
                query[param["name"]] = value
            elif param["in"] == "header":
                headers[param["name"]] = value
        body = None
        content = deref(op.get("requestBody", {})).get("content", {})
        if "application/json" in content:
            body = sample(content["application/json"].get("schema", {}))
        status, response = None, None
        for code, resp in op.get("responses", {}).items():
            if code.startswith("2") and code.isdigit():
                status = int(code)
                rc = deref(resp).get("content", {})
                if "application/json" in rc:
                    response = sample(rc["application/json"].get("schema", {}))
                break
        scenarios.append({"name": f"{method.upper()} {path}", "method": method.upper(), "uri": uri, "query": query,
                          "headers": headers, "body": body, "status": status or 200, "response": response})

# For the Customers 1st API: a list endpoint returning a full page of 100 customers
listing = spec["paths"].get("/customers", {}).get("get", {}).get("responses", {}).get("200")
if listing:
    page = sample(deref(listing)["content"]["application/json"]["schema"], list_len=100)
    scenarios.append({"name": "GET /customers (100 per page)", "method": "GET", "uri": "/customers", "query": {},
                      "headers": {}, "body": None, "status": 200, "response": page})
with open(sys.argv[2], "w") as f:
    json.dump(scenarios, f)
print(len(scenarios), "scenarios", file=sys.stderr)
