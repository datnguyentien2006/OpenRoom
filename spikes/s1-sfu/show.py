import json, sys
p = sys.argv[1]
d = json.load(open(p))
top = {k: v for k, v in d.items() if k != "per_receiver"}
print(json.dumps(top, indent=1))
print("--- per_receiver")
for r in d.get("per_receiver", [])[:8]:
    print(" ", r)