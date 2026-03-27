#!/usr/bin/env python3
"""LocalStack Health Check."""

import sys
import json
import http.client

if __name__ == "__main__":
    client = http.client.HTTPConnection("localhost", 4566)
    client.request("GET", "/_localstack/init")

    if not json.load(client.getresponse()).get("completed", {}).get("READY"):
        sys.exit(1)

    client.request("GET", "/_localstack/init")

    services = (data := json.load(client.getresponse())).get("services", {})

    sys.exit(
        1
        if any(set(services.values()).difference({"running", "available"}))
        else 0
    )
