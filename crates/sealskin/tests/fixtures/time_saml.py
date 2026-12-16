"""Time the Python server's XML signature check on the documents `benches/xmldsig.rs` times.

The same three Responses of `saml/verify.json`, through `app.sso._verify_xml`
(the document read and its signature verified by signxml) and
`app.sso._signed_assertion` (the whole consumer read), each as the median of
seven runs of as many calls as fill about a second. Run from the repository root
with the server's Python: `python crates/sealskin/tests/fixtures/time_saml.py`.
"""

import base64
import json
import os
import statistics
import sys
import timeit

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "saml")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from cryptography import x509  # noqa: E402

from app import sso  # noqa: E402

CASES = ("keycloak response signed", "okta response and assertion signed", "azure assertion signed")


def main():
    """Print the median time of each check on each document."""
    with open(os.path.join(HERE, "verify.json"), encoding="utf-8") as handle:
        corpus = json.load(handle)
    cert = x509.load_der_x509_certificate(base64.b64decode(corpus["certs"]["rsa2048"]))
    for name in CASES:
        case = next(c for c in corpus["cases"] if c["name"] == name)
        document = case["document"].encode()
        location = "./" if case["location"] == "root" else f"./{{{sso.SAML}}}Assertion/"
        for label, call in (
            ("verify", lambda d=document, at=location: sso._verify_xml(d, at, [cert])),
            ("signed assertion", lambda d=document: sso._signed_assertion(d, {"certs": [cert]})),
        ):
            timer = timeit.Timer(call)
            number, _ = timer.autorange()
            runs = [seconds / number for seconds in timer.repeat(7, number)]
            print(f"{label} {name}: {statistics.median(runs) * 1e6:.1f} µs")


if __name__ == "__main__":
    main()
