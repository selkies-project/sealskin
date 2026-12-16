"""Write what the Python server decides of XML signatures, canonical forms, and base64 texts, for the Rust server's tests.

The Python server checks a SAML message's signature with signxml over lxml
(`app.sso._verify_xml`, `_signed_assertion`); the Rust server's `xmldsig` is
held to what that answers, case by case:

* `saml/c14n.json`: documents, an element of each, and its canonical form under
  each of the six canonicalization methods (and prefix lists for the exclusive
  ones), as signxml canonicalizes a referenced element.
* `saml/base64.json`: texts and what Python's non-validating `b64decode`, which
  signxml reads digests and signatures with, makes of them.
* `saml/verify.json`: signed documents shaped as Keycloak, Okta, and Azure AD
  send them, logout requests, every signature and digest method signxml knows,
  key info that matches the certificate or not, schema breaks, and the
  signature wrapping corpus (SAML Raider's XSW1-8, comment injection, duplicate
  IDs, a stripped signature, the wrong certificate, a digest mismatch): what
  `_verify_xml` answers (the signed bytes, a refusal, or an exception it lets
  out), and for a Response what `_signed_assertion` reads from it.
  Where `xmlsec1` is on `PATH`, its verdict on the same signature is recorded
  beside Python's.
* `saml/verify-mldsa.json`: the same for ML-DSA signatures under a
  SignatureContext: signed with the one they carry, with another, or with none,
  contexts the schema or signxml's strict base64 refuses, and the wrapping
  corpus signed so.

Keys are made at run time and thrown away; only certificates are written. The
documents are signed here by applying signxml's own verification steps, so a
signature Python accepts is one its verifier computed. Run from the repository
root with the server's Python, naming the fixtures to write (all by default):
`python crates/sealskin/tests/fixtures/write_saml.py verify-mldsa`.
"""

import base64
import datetime
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "saml")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from cryptography import x509  # noqa: E402
from cryptography.hazmat.primitives import hashes, serialization  # noqa: E402
from cryptography.hazmat.primitives.asymmetric import dsa, ec, mldsa, padding, rsa, utils  # noqa: E402
from cryptography.x509.oid import NameOID  # noqa: E402
from lxml import etree  # noqa: E402
from signxml import SignatureConfiguration, XMLVerifier  # noqa: E402
from signxml.algorithms import CanonicalizationMethod  # noqa: E402

from app import sso  # noqa: E402

DS = "http://www.w3.org/2000/09/xmldsig#"
DSIG11 = "http://www.w3.org/2009/xmldsig11#"
EC_NS = "http://www.w3.org/2001/10/xml-exc-c14n#"
MORE = "http://www.w3.org/2001/04/xmldsig-more#"
MORE26 = "http://www.w3.org/2026/08/xmldsig-more#"
SAMLP = "urn:oasis:names:tc:SAML:2.0:protocol"
SAML = "urn:oasis:names:tc:SAML:2.0:assertion"
C14N = {
    "inc": "http://www.w3.org/TR/2001/REC-xml-c14n-20010315",
    "inc#c": "http://www.w3.org/TR/2001/REC-xml-c14n-20010315#WithComments",
    "inc11": "http://www.w3.org/2006/12/xml-c14n11",
    "inc11#c": "http://www.w3.org/2006/12/xml-c14n11#WithComments",
    "exc": "http://www.w3.org/2001/10/xml-exc-c14n#",
    "exc#c": "http://www.w3.org/2001/10/xml-exc-c14n#WithComments",
}
ENVELOPED = "http://www.w3.org/2000/09/xmldsig#enveloped-signature"
DIGESTS = {
    "sha1": ("http://www.w3.org/2000/09/xmldsig#sha1", hashes.SHA1),
    "sha224": ("http://www.w3.org/2001/04/xmldsig-more#sha224", hashes.SHA224),
    "sha256": ("http://www.w3.org/2001/04/xmlenc#sha256", hashes.SHA256),
    "sha384": ("http://www.w3.org/2001/04/xmldsig-more#sha384", hashes.SHA384),
    "sha512": ("http://www.w3.org/2001/04/xmlenc#sha512", hashes.SHA512),
    "sha3-224": ("http://www.w3.org/2007/05/xmldsig-more#sha3-224", hashes.SHA3_224),
    "sha3-256": ("http://www.w3.org/2007/05/xmldsig-more#sha3-256", hashes.SHA3_256),
    "sha3-384": ("http://www.w3.org/2007/05/xmldsig-more#sha3-384", hashes.SHA3_384),
    "sha3-512": ("http://www.w3.org/2007/05/xmldsig-more#sha3-512", hashes.SHA3_512),
}
HASHES = {name: implementation for name, (_, implementation) in DIGESTS.items()}
NOW = datetime.datetime.now(datetime.UTC)
RANDOM = random.Random(20261216)
VERIFIER = XMLVerifier()
VERIFIER.config = SignatureConfiguration()


# --- keys and certificates -------------------------------------------------------


def certificate(key, name, not_before=datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC), years=20, signer=None):
    """A self-signed certificate of `key` (or one `signer` signs, for keys that cannot sign one)."""
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, name)])
    issuer_key = signer or key
    algorithm = None if isinstance(issuer_key, mldsa.MLDSA65PrivateKey) else hashes.SHA256()
    return (
        x509.CertificateBuilder()
        .subject_name(subject)
        .issuer_name(subject)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(not_before)
        .not_valid_after(not_before.replace(year=not_before.year + years))
        .sign(issuer_key, algorithm)
    )


SIGNER = rsa.generate_private_key(65537, 2048)
KEYS = {
    "rsa2048": SIGNER,
    "rsa1024": rsa.generate_private_key(65537, 1024),
    "rsa3072": rsa.generate_private_key(65537, 3072),
    "rsa4096": rsa.generate_private_key(65537, 4096),
    "p256": ec.generate_private_key(ec.SECP256R1()),
    "p384": ec.generate_private_key(ec.SECP384R1()),
    "p521": ec.generate_private_key(ec.SECP521R1()),
    "k256": ec.generate_private_key(ec.SECP256K1()),
    "p192": ec.generate_private_key(ec.SECP192R1()),
    "dsa": dsa.generate_private_key(2048),
    "mldsa44": mldsa.MLDSA44PrivateKey.generate(),
    "mldsa65": mldsa.MLDSA65PrivateKey.generate(),
    "mldsa87": mldsa.MLDSA87PrivateKey.generate(),
    "other": rsa.generate_private_key(65537, 2048),
}
CERTS = {
    name: certificate(key, f"saml-fixture-{name}", signer=SIGNER if name.startswith(("dsa", "mldsa", "p192")) else None)
    for name, key in KEYS.items()
}
CERTS["expired"] = certificate(SIGNER, "saml-fixture-expired", datetime.datetime(2020, 1, 1, tzinfo=datetime.UTC), 1)
CERTS["future"] = certificate(SIGNER, "saml-fixture-future", datetime.datetime(2040, 1, 1, tzinfo=datetime.UTC), 5)
KEYS["expired"] = KEYS["future"] = SIGNER


def der(name):
    """The certificate `name` as base64 DER."""
    return base64.b64encode(CERTS[name].public_bytes(serialization.Encoding.DER)).decode()


# --- canonicalization corpus ----------------------------------------------------


def c14n_reference(element, method, prefixes):
    """Canonicalize `element` as signxml canonicalizes a referenced element (`_apply_transforms`)."""
    reparsed = VERIFIER._fromstring(VERIFIER._tostring(element))
    return VERIFIER._c14n(reparsed, CanonicalizationMethod(C14N[method]), inclusive_ns_prefixes=prefixes)


def c14n_in_place(element, method, prefixes):
    """Canonicalize `element` where it stands, as signxml canonicalizes the SignedInfo it found."""
    return VERIFIER._c14n(element, CanonicalizationMethod(C14N[method]), inclusive_ns_prefixes=prefixes)


HAND_DOCUMENTS = [
    # The W3C Canonical XML examples that need no DTD
    '<?xml version="1.0"?>\n\n<?xml-stylesheet   href="doc.xsl"\n   type="text/xsl"   ?>\n\n<doc>Hello, world!<!-- Comment 1 --></doc>\n\n<?pi-without-data     ?>\n\n<!-- Comment 2 -->\n\n<!-- Comment 3 -->',
    '<doc>\n   <clean>   </clean>\n   <dirty>   A   B   </dirty>\n   <mixed>\n      A\n      <clean>   </clean>\n      B\n      <dirty>   A   B   </dirty>\n      C\n   </mixed>\n</doc>',
    '<doc>\n   <e1   />\n   <e2   ></e2>\n   <e3   name = "elem3"   id="elem3"   />\n   <e4   name="elem4"   id="elem4"   ></e4>\n   <e5 a:attr="out" b:attr="sorted" attr2="all" attr="I\'m"\n      xmlns:b="http://www.ietf.org"\n      xmlns:a="http://www.w3.org"\n      xmlns="http://example.org"/>\n   <e6 xmlns="" xmlns:a="http://www.w3.org">\n      <e7 xmlns="http://www.ietf.org">\n         <e8 xmlns="" xmlns:a="http://www.w3.org">\n            <e9 xmlns="" xmlns:a="http://www.ietf.org"/>\n         </e8>\n      </e7>\n   </e6>\n</doc>',
    '<doc>\n   <text>First line&#x0d;&#10;Second line</text>\n   <value>&#x32;</value>\n   <compute><![CDATA[value>"0" && value<"10" ?"valid":"error"]]></compute>\n   <compute expr=\'value>"0" &amp;&amp; value&lt;"10" ?"valid":"error"\'>valid</compute>\n   <norm attr=\' &apos;   &#x20;&#13;&#xa;&#9;   &apos; \'/>\n</doc>',
    '<?xml version="1.0" encoding="UTF-8"?>\n<doc>&#169;</doc>',
    # Namespaces: inherited, superfluous, undeclared, and visibly used by attributes only
    '<n0:local xmlns:n0="foo:bar" xmlns:n3="ftp://example.org"><n1:elem2 xmlns:n1="http://example.net" xml:lang="en"><n3:stuff xmlns:n3="ftp://example.org"/></n1:elem2></n0:local>',
    '<n2:pdu xmlns:n1="http://example.com" xmlns:n2="http://foo.example" xml:lang="fr" xml:space="retain"><n1:elem2 xmlns:n1="http://example.net" xml:lang="en"><n3:stuff xmlns:n3="ftp://example.org"/></n1:elem2></n2:pdu>',
    '<a xmlns="urn:x" xmlns:p="urn:p"><b xmlns=""><c p:at="1" xmlns:q="urn:q"><q:d/></c></b><e xmlns="urn:x"/></a>',
    '<r xmlns:a="urn:a" xmlns:b="urn:b"><s b:z="1" a:z="2" z="3" a:y="4"><t xmlns:a="urn:a2" a:x="5"/></s></r>',
    '<r xmlns="urn:d"><s xmlns="urn:d"><t xmlns=""><u xmlns=""/></t></s></r>',
    '<r xml:lang="de" xml:space="preserve" xmlns:x="urn:x"><s xml:lang="en"><t x:a="&lt;&amp;&gt;&quot;\'"/></s></r>',
    # Text and attribute escapes, carriage returns, tabs, and characters outside the BMP
    '<r a="&#9;&#10;&#13;&lt;&gt;&amp;&quot;\'">&#13;&#9;&lt;&gt;&amp;"\'\U0001f600 ]]&gt; é</r>',
    '<r>\r\n line\r two\n</r>',
    '<r a="x\ty\nz"/>',
    # Comments and processing instructions inside
    '<r><!--c1--><?pi data?><s><!-- c2 --><?pi2?></s>text<!--c3-->tail</r>',
    # An element whose ancestors declare namespaces it never uses
    '<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns="urn:default"><saml:Assertion ID="a1"><saml:Issuer>i</saml:Issuer><saml:AttributeStatement><saml:Attribute><saml:AttributeValue xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="xs:string">v</saml:AttributeValue></saml:Attribute></saml:AttributeStatement><plain/></saml:Assertion></samlp:Response>',
    # The default namespace undeclared under a parent that declares one
    '<a xmlns="urn:a"><b xmlns=""><c/></b></a>',
    '<a xmlns:p="urn:p"><p:b><c xmlns:p="urn:p"><p:d/></c></p:b></a>',
]


def random_document(rng):
    """A random document of namespaced elements, attributes, text, comments, and instructions."""
    uris = ["urn:a", "urn:b", "urn:c", "http://example.org/x"]
    prefixes = ["", "a", "b", "c"]
    texts = ["", "t", " ", "&amp;", "&lt;x&gt;", "&#13;", "&#9;", "é", "\U0001f600", "\"q'", "<![CDATA[<&>]]>", "\n  "]

    def element(depth, scope):
        tag_prefix = rng.choice(prefixes)
        declarations = {}
        if rng.random() < 0.4 or (tag_prefix and tag_prefix not in scope):
            declarations[tag_prefix] = rng.choice(uris)
        for _ in range(rng.randrange(0, 2)):
            declarations[rng.choice(prefixes)] = rng.choice(uris + ([""] if True else []))
        if tag_prefix in declarations and declarations[tag_prefix] == "" and tag_prefix:
            declarations[tag_prefix] = rng.choice(uris)
        inner = dict(scope)
        for prefix, uri in declarations.items():
            if prefix and uri == "":
                declarations[prefix] = rng.choice(uris)
            inner[prefix] = declarations[prefix]
        if tag_prefix and tag_prefix not in inner:
            declarations[tag_prefix] = inner[tag_prefix] = rng.choice(uris)
        name = f"{tag_prefix}:e{rng.randrange(3)}" if tag_prefix else f"e{rng.randrange(3)}"
        attributes = []
        used = set()
        for _ in range(rng.randrange(0, 4)):
            prefix = rng.choice(["", "", "a", "b", "xml"])
            local = rng.choice(["x", "y", "id", "lang"])
            if prefix == "xml":
                local = rng.choice(["lang", "space", "base", "id"])
            elif prefix and prefix not in inner:
                declarations[prefix] = inner[prefix] = rng.choice(uris)
            key = (inner.get(prefix, "xml") if prefix else "", local)
            if key in used:
                continue
            used.add(key)
            value = rng.choice(["v", "", " a  b ", "&quot;&amp;&lt;", "&#9;&#10;&#13;", "é", "default" if local == "space" else "1"])
            attributes.append(f'{prefix + ":" if prefix else ""}{local}="{value}"')
        names = "".join(f' xmlns{":" + p if p else ""}="{u}"' for p, u in declarations.items())
        head = f"<{name}{names}{''.join(' ' + a for a in attributes)}"
        if depth > 3 or rng.random() < 0.25:
            return head + "/>"
        parts = []
        for _ in range(rng.randrange(0, 4)):
            roll = rng.random()
            if roll < 0.5:
                parts.append(element(depth + 1, inner))
            elif roll < 0.8:
                parts.append(rng.choice(texts))
            elif roll < 0.9:
                parts.append(f"<!--{rng.choice(['', ' c ', 'x-y'])}-->")
            else:
                parts.append(f"<?p{rng.randrange(2)} {rng.choice(['', 'data', 'a b'])}?>")
        return head + ">" + "".join(parts) + f"</{name}>"

    prolog = rng.choice(["", "<!--before-->", "<?pi before?>\n"])
    return prolog + element(0, {})


def element_path(root, element):
    """The child-element indexes that lead from `root` to `element`."""
    path = []
    while element is not root:
        parent = element.getparent()
        path.append([child for child in parent if isinstance(child.tag, str)].index(element))
        element = parent
    return path[::-1]


def outcome(call):
    """What `call` returns as text, or the exception it raises as `error: <class>`."""
    try:
        return {"out": call().decode()}
    except Exception as exc:  # noqa: BLE001
        return {"error": type(exc).__name__}


def c14n_corpus():
    """The canonicalization cases: hand-written documents and random ones, each element picked under each method."""
    documents = list(HAND_DOCUMENTS) + [random_document(RANDOM) for _ in range(100)]
    cases = []
    for document in documents:
        try:
            root = etree.fromstring(document.encode(), parser=etree.XMLParser(resolve_entities=False))
        except etree.XMLSyntaxError:
            continue
        elements = [e for e in root.iter() if isinstance(e.tag, str)]
        picked = [root] + RANDOM.sample(elements[1:], min(2, len(elements) - 1))
        entry = {"document": document, "elements": []}
        for element in picked:
            results = []
            for method in C14N:
                prefix_lists = [None]
                if method.startswith("exc"):
                    # No empty token: lxml keeps one only once its thread's name dictionary
                    # holds the empty string, which depends on what it parsed before.
                    prefix_lists += [["a"], ["#default"], ["a", "b", "#default"], ["c", "b"]]
                for prefixes in prefix_lists:
                    reference = outcome(lambda e=element, m=method, p=prefixes: c14n_reference(e, m, p))
                    in_place = outcome(lambda e=element, m=method, p=prefixes: c14n_in_place(e, m, p))
                    result = {"method": method, "prefixes": prefixes, **reference}
                    if in_place != reference:
                        result["in_place"] = in_place
                    results.append(result)
            entry["elements"].append({"path": element_path(root, element), "results": results})
        cases.append(entry)
    return cases


# --- base64 ----------------------------------------------------------------------


def base64_corpus():
    """Texts as SignatureValue and DigestValue carry them, and what `base64.b64decode` makes of them."""
    alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    texts = ["", "QQ==", "QQ", "QQ=", "QUI=", "QUJD", "Q", "=", "==QQ", "QQ==QUI=", "Q=Q=", "QQ==\n", " Q Q = = ", "QQ*=", "-_-_", "QUJD\nREVG\r\n", "QQ===", "Q===", "QUJDRA", "QUJDRA=", "éQQ==", "QU\tJD", "QR==", "QUK=", "QQ=A", "Q Q==", "QQ= =", "*QQ==", "QQ==*", "Q*Q==", "QUJD QUJD", "QUJD  QUJD", "QUJD\n\nQUJD"]
    for _ in range(300):
        size = RANDOM.randrange(0, 14)
        text = "".join(RANDOM.choice(alphabet + "  \n=*-_.") if RANDOM.random() < 0.25 else RANDOM.choice(alphabet) for _ in range(size))
        texts.append(text)
    schema = etree.XMLSchema(etree.fromstring(
        b'<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"><xs:element name="v" type="xs:base64Binary"/></xs:schema>'
    ))
    cases = []
    for text in texts:
        element = etree.Element("v")
        try:
            element.text = text
            valid = schema.validate(element)
        except ValueError:
            valid = None
        try:
            case = {"text": text, "bytes": base64.b64decode(text).hex()}
        except Exception as exc:  # noqa: BLE001
            case = {"text": text, "error": type(exc).__name__}
        case["schema_valid"] = valid
        cases.append(case)
    return cases


# --- signing --------------------------------------------------------------------

SIGNATURE_METHODS = {
    "rsa-sha1": ("http://www.w3.org/2000/09/xmldsig#rsa-sha1", "rsa", "sha1"),
    "rsa-sha224": (MORE + "rsa-sha224", "rsa", "sha224"),
    "rsa-sha256": (MORE + "rsa-sha256", "rsa", "sha256"),
    "rsa-sha384": (MORE + "rsa-sha384", "rsa", "sha384"),
    "rsa-sha512": (MORE + "rsa-sha512", "rsa", "sha512"),
    "pss-sha224": ("http://www.w3.org/2007/05/xmldsig-more#sha224-rsa-MGF1", "pss", "sha224"),
    "pss-sha256": ("http://www.w3.org/2007/05/xmldsig-more#sha256-rsa-MGF1", "pss", "sha256"),
    "pss-sha384": ("http://www.w3.org/2007/05/xmldsig-more#sha384-rsa-MGF1", "pss", "sha384"),
    "pss-sha512": ("http://www.w3.org/2007/05/xmldsig-more#sha512-rsa-MGF1", "pss", "sha512"),
    "pss-sha3-224": ("http://www.w3.org/2007/05/xmldsig-more#sha3-224-rsa-MGF1", "pss", "sha3-224"),
    "pss-sha3-256": ("http://www.w3.org/2007/05/xmldsig-more#sha3-256-rsa-MGF1", "pss", "sha3-256"),
    "pss-sha3-512": ("http://www.w3.org/2007/05/xmldsig-more#sha3-512-rsa-MGF1", "pss", "sha3-512"),
    "ecdsa-sha1": (MORE + "ecdsa-sha1", "ecdsa", "sha1"),
    "ecdsa-sha224": (MORE + "ecdsa-sha224", "ecdsa", "sha224"),
    "ecdsa-sha256": (MORE + "ecdsa-sha256", "ecdsa", "sha256"),
    "ecdsa-sha384": (MORE + "ecdsa-sha384", "ecdsa", "sha384"),
    "ecdsa-sha512": (MORE + "ecdsa-sha512", "ecdsa", "sha512"),
    "ecdsa-sha3-224": ("http://www.w3.org/2021/04/xmldsig-more#ecdsa-sha3-224", "ecdsa", "sha3-224"),
    "ecdsa-sha3-256": ("http://www.w3.org/2021/04/xmldsig-more#ecdsa-sha3-256", "ecdsa", "sha3-256"),
    "ecdsa-sha3-384": ("http://www.w3.org/2021/04/xmldsig-more#ecdsa-sha3-384", "ecdsa", "sha3-384"),
    "dsa-sha256": ("http://www.w3.org/2009/xmldsig11#dsa-sha256", "dsa", "sha256"),
    "hmac-sha256": (MORE + "hmac-sha256", "hmac", "sha256"),
    "ml-dsa-44": (MORE26 + "ml-dsa-44", "mldsa", None),
    "ml-dsa-65": (MORE26 + "ml-dsa-65", "mldsa", None),
    "ml-dsa-87": (MORE26 + "ml-dsa-87", "mldsa", None),
}


def raw_signature(key, method, data, context=b""):
    """Sign `data` with `key` as the XML signature method `method` encodes the signature (ML-DSA under `context`)."""
    _, family, digest = SIGNATURE_METHODS[method]
    if family == "rsa":
        return key.sign(data, padding.PKCS1v15(), HASHES[digest]())
    if family == "pss":
        algorithm = HASHES[digest]()
        return key.sign(data, padding.PSS(padding.MGF1(algorithm), algorithm.digest_size), algorithm)
    if family == "ecdsa":
        r, s = utils.decode_dss_signature(key.sign(data, ec.ECDSA(HASHES[digest]())))
        size = (key.curve.key_size + 7) // 8
        return r.to_bytes(size, "big") + s.to_bytes(size, "big")
    if family == "dsa":
        r, s = utils.decode_dss_signature(key.sign(data, HASHES[digest]()))
        return r.to_bytes(32, "big") + s.to_bytes(32, "big")
    if family == "mldsa":
        return key.sign(data, context)
    return b"\0" * 32


def ds(prefix, name):
    """A tag of the signature namespace written with `prefix` (empty for the default namespace)."""
    return f"{prefix}:{name}" if prefix else name


def signature_xml(
    uri,
    *,
    prefix="ds",
    method="rsa-sha256",
    digest="sha256",
    c14n="exc",
    c14n_prefixes=None,
    transforms=(ENVELOPED, "exc"),
    transform_prefixes=None,
    key_info="x509",
    cert="rsa2048",
    extra_signed_info="",
    method_children="",
    extra_reference_attributes="",
    extra_signature="",
    reference_count=1,
):
    """A Signature element with empty digest and signature values, to be filled by `sign`."""
    p = prefix
    declaration = f' xmlns{":" + p if p else ""}="{DS}"'
    canonicalization = f'<{ds(p, "CanonicalizationMethod")} Algorithm="{C14N[c14n]}"'
    if c14n_prefixes is not None:
        canonicalization += f'><ec:InclusiveNamespaces xmlns:ec="{EC_NS}" PrefixList="{c14n_prefixes}"/></{ds(p, "CanonicalizationMethod")}>'
    else:
        canonicalization += "/>"
    transform_xml = ""
    if transforms is not None:
        items = []
        for transform in transforms:
            algorithm = C14N.get(transform, transform)
            if transform_prefixes is not None and transform.startswith("exc"):
                items.append(
                    f'<{ds(p, "Transform")} Algorithm="{algorithm}"><ec:InclusiveNamespaces xmlns:ec="{EC_NS}" PrefixList="{transform_prefixes}"/></{ds(p, "Transform")}>'
                )
            else:
                items.append(f'<{ds(p, "Transform")} Algorithm="{algorithm}"/>')
        transform_xml = f'<{ds(p, "Transforms")}>{"".join(items)}</{ds(p, "Transforms")}>'
    uri_attribute = "" if uri is None else f' URI="{uri}"'
    reference = (
        f'<{ds(p, "Reference")}{uri_attribute}{extra_reference_attributes}>{transform_xml}'
        f'<{ds(p, "DigestMethod")} Algorithm="{DIGESTS[digest][0]}"/><{ds(p, "DigestValue")}></{ds(p, "DigestValue")}></{ds(p, "Reference")}>'
    )
    keys = {
        "none": "",
        "x509": f'<{ds(p, "KeyInfo")}><{ds(p, "X509Data")}><{ds(p, "X509Certificate")}>{der(cert)}</{ds(p, "X509Certificate")}></{ds(p, "X509Data")}></{ds(p, "KeyInfo")}>',
        "keyname": f'<{ds(p, "KeyInfo")}><{ds(p, "KeyName")}>kid-1</{ds(p, "KeyName")}><{ds(p, "X509Data")}><{ds(p, "X509Certificate")}>{der(cert)}</{ds(p, "X509Certificate")}></{ds(p, "X509Data")}></{ds(p, "KeyInfo")}>',
    }
    key_xml = keys.get(key_info, key_info)
    method_end = f'>{method_children}</{ds(p, "SignatureMethod")}>' if method_children else "/>"
    return (
        f'<{ds(p, "Signature")}{declaration}><{ds(p, "SignedInfo")}>{canonicalization}'
        f'<{ds(p, "SignatureMethod")} Algorithm="{SIGNATURE_METHODS[method][0]}"{method_end}'
        f'{reference * reference_count}{extra_signed_info}</{ds(p, "SignedInfo")}>'
        f'<{ds(p, "SignatureValue")}></{ds(p, "SignatureValue")}>{key_xml}{extra_signature}</{ds(p, "Signature")}>'
    )


def find_signature(root, location):
    """The Signature signxml reads at `location` (`./` or a child element's path)."""
    return root.find(f"{location}{{{DS}}}Signature")


def sign(
    document, location, key_name="rsa2048", method="rsa-sha256", c14n="exc", c14n_prefixes=None, signature_index=0, context=b""
):
    """Fill in the digest and signature values of the signature at `location` in `document`.

    The digest is the one signxml's verifier computes for the reference, and the
    signature is over the SignedInfo as its verifier canonicalizes it (an ML-DSA
    one under `context`, whatever the document's SignatureContext says).
    """
    root = etree.fromstring(document.encode(), parser=etree.XMLParser(resolve_entities=False))
    signatures = list(root.iter(f"{{{DS}}}Signature"))
    signature = find_signature(root, location) if location is not None else signatures[signature_index]
    for reference in signature.findall(f"{{{DS}}}SignedInfo/{{{DS}}}Reference"):
        copy = etree.fromstring(etree.tostring(root), parser=etree.XMLParser(resolve_entities=False))
        copied_signature = [s for s in copy.iter(f"{{{DS}}}Signature")][signatures.index(signature)]
        try:
            payload = VERIFIER._resolve_reference(copy, reference)
            etree.strip_tags(payload, etree.Comment)
            canonical = VERIFIER._apply_transforms(
                payload, transforms_node=reference.find(f"{{{DS}}}Transforms"), signature=copied_signature
            )
            algorithm = reference.find(f"{{{DS}}}DigestMethod").get("Algorithm")
            digest_name = next(name for name, (uri, _) in DIGESTS.items() if uri == algorithm)
            hasher = hashes.Hash(HASHES[digest_name]())
            hasher.update(canonical)
            value = hasher.finalize()
        except Exception:  # noqa: BLE001
            # A reference signxml cannot follow gets a stand-in digest, so the verifier reaches its refusal of it.
            value = b"\0" * 32
        reference.find(f"{{{DS}}}DigestValue").text = base64.b64encode(value).decode()
    standalone = VERIFIER._fromstring(VERIFIER._tostring(signature))
    signed_info = standalone.find(f"{{{DS}}}SignedInfo")
    prefixes = c14n_prefixes.split(" ") if c14n_prefixes is not None else None
    canonical = VERIFIER._c14n(signed_info, CanonicalizationMethod(C14N[c14n]), inclusive_ns_prefixes=prefixes)
    value = raw_signature(KEYS[key_name], method, canonical, context)
    signature.find(f"{{{DS}}}SignatureValue").text = base64.b64encode(value).decode()
    return etree.tostring(root).decode()


# --- documents ----------------------------------------------------------------------

ACS = "https://sealskin.test/api/auth/saml/acs"
SP = "https://sealskin.test/api/auth/saml/metadata"
REQUEST = "_req-fixture"
IDP = "https://idp.fixture.test/realms/saml"
LATER = "2046-01-01T00:00:00Z"


def keycloak(signature="", assertion_signature="", name_id="alice", extra_assertion=""):
    """A Response shaped as Keycloak sends it: one namespace declaration each at the top, `ID_` identifiers."""
    return (
        f'<samlp:Response xmlns:samlp="{SAMLP}" xmlns:saml="{SAML}" Destination="{ACS}" ID="ID_r1" '
        f'InResponseTo="{REQUEST}" IssueInstant="2026-12-16T00:00:00.000Z" Version="2.0">'
        f"<saml:Issuer>{IDP}</saml:Issuer>{signature}"
        f'<samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status>'
        f'<saml:Assertion xmlns="{SAML}" ID="ID_a1" IssueInstant="2026-12-16T00:00:00.000Z" Version="2.0">'
        f"<saml:Issuer>{IDP}</saml:Issuer>{assertion_signature}"
        f'<saml:Subject><saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified">{name_id}</saml:NameID>'
        f'<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer">'
        f'<saml:SubjectConfirmationData InResponseTo="{REQUEST}" NotOnOrAfter="{LATER}" Recipient="{ACS}"/>'
        f"</saml:SubjectConfirmation></saml:Subject>"
        f'<saml:Conditions NotBefore="2026-01-01T00:00:00.000Z" NotOnOrAfter="{LATER}"><saml:AudienceRestriction>'
        f"<saml:Audience>{SP}</saml:Audience></saml:AudienceRestriction></saml:Conditions>"
        f'<saml:AuthnStatement AuthnInstant="2026-12-16T00:00:00.000Z" SessionIndex="s-1" SessionNotOnOrAfter="{LATER}">'
        f"<saml:AuthnContext><saml:AuthnContextClassRef>urn:oasis:names:tc:SAML:2.0:ac:classes:unspecified</saml:AuthnContextClassRef>"
        f"</saml:AuthnContext></saml:AuthnStatement>"
        f'<saml:AttributeStatement><saml:Attribute FriendlyName="email" Name="urn:oid:1.2.840.113549.1.9.1" '
        f'NameFormat="urn:oasis:names:tc:SAML:2.0:attrname-format:uri"><saml:AttributeValue '
        f'xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" '
        f'xsi:type="xs:string">alice@example.test</saml:AttributeValue></saml:Attribute>'
        f'<saml:Attribute Name="Role" NameFormat="urn:oasis:names:tc:SAML:2.0:attrname-format:basic">'
        f"<saml:AttributeValue>sealskin-users</saml:AttributeValue></saml:Attribute></saml:AttributeStatement>"
        f"{extra_assertion}</saml:Assertion></samlp:Response>"
    )


def okta(response_signature="", assertion_signature=""):
    """A Response shaped as Okta sends it: `saml2p`/`saml2` prefixes declared where used, both levels signed."""
    return (
        f'<saml2p:Response xmlns:saml2p="{SAMLP}" Destination="{ACS}" ID="id9381012" InResponseTo="{REQUEST}" '
        f'IssueInstant="2026-12-16T00:00:00.000Z" Version="2.0" xmlns:xs="http://www.w3.org/2001/XMLSchema">'
        f'<saml2:Issuer xmlns:saml2="{SAML}" Format="urn:oasis:names:tc:SAML:2.0:nameid-format:entity">http://www.okta.com/exk1</saml2:Issuer>'
        f"{response_signature}"
        f'<saml2p:Status xmlns:saml2p="{SAMLP}"><saml2p:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></saml2p:Status>'
        f'<saml2:Assertion xmlns:saml2="{SAML}" ID="id9381013" IssueInstant="2026-12-16T00:00:00.000Z" Version="2.0">'
        f'<saml2:Issuer Format="urn:oasis:names:tc:SAML:2.0:nameid-format:entity">http://www.okta.com/exk1</saml2:Issuer>'
        f"{assertion_signature}"
        f'<saml2:Subject><saml2:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">bob@example.test</saml2:NameID>'
        f'<saml2:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml2:SubjectConfirmationData '
        f'InResponseTo="{REQUEST}" NotOnOrAfter="{LATER}" Recipient="{ACS}"/></saml2:SubjectConfirmation></saml2:Subject>'
        f'<saml2:Conditions NotBefore="2026-01-01T00:00:00.000Z" NotOnOrAfter="{LATER}"><saml2:AudienceRestriction>'
        f"<saml2:Audience>{SP}</saml2:Audience></saml2:AudienceRestriction></saml2:Conditions>"
        f'<saml2:AuthnStatement AuthnInstant="2026-12-16T00:00:00.000Z" SessionIndex="id1"><saml2:AuthnContext>'
        f"<saml2:AuthnContextClassRef>urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport</saml2:AuthnContextClassRef>"
        f"</saml2:AuthnContext></saml2:AuthnStatement><saml2:AttributeStatement>"
        f'<saml2:Attribute Name="groups" NameFormat="urn:oasis:names:tc:SAML:2.0:attrname-format:unspecified">'
        f'<saml2:AttributeValue xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="xs:string">Everyone</saml2:AttributeValue>'
        f"</saml2:Attribute></saml2:AttributeStatement></saml2:Assertion></saml2p:Response>"
    )


def azure(assertion_signature="", response_signature=""):
    """A Response shaped as Azure AD (Entra ID) sends it: the assertion and its signature in default namespaces."""
    return (
        f'<samlp:Response ID="_6c3a5c4e-0000-4b8e-9d0e-1" Version="2.0" IssueInstant="2026-12-16T00:00:00.000Z" '
        f'Destination="{ACS}" InResponseTo="{REQUEST}" xmlns:samlp="{SAMLP}">'
        f'<Issuer xmlns="{SAML}">https://sts.windows.net/00000000-0000-0000-0000-000000000001/</Issuer>{response_signature}'
        f'<samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status>'
        f'<Assertion ID="_d71a3a8e-9fcc-45b0-a2b8-1" IssueInstant="2026-12-16T00:00:00.000Z" Version="2.0" xmlns="{SAML}">'
        f"<Issuer>https://sts.windows.net/00000000-0000-0000-0000-000000000001/</Issuer>{assertion_signature}"
        f'<Subject><NameID Format="urn:oasis:names:tc:SAML:2.0:nameid-format:persistent">Yq1Xb7c</NameID>'
        f'<SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><SubjectConfirmationData '
        f'InResponseTo="{REQUEST}" NotOnOrAfter="{LATER}" Recipient="{ACS}"/></SubjectConfirmation></Subject>'
        f'<Conditions NotBefore="2026-01-01T00:00:00.000Z" NotOnOrAfter="{LATER}"><AudienceRestriction>'
        f"<Audience>{SP}</Audience></AudienceRestriction></Conditions><AttributeStatement>"
        f'<Attribute Name="http://schemas.microsoft.com/identity/claims/tenantid"><AttributeValue>00000000-0000-0000-0000-000000000001</AttributeValue></Attribute>'
        f'<Attribute Name="http://schemas.xmlsoap.org/ws/2005/05/identity/claims/name"><AttributeValue>carol@example.test</AttributeValue></Attribute>'
        f'<Attribute Name="http://schemas.microsoft.com/ws/2008/06/identity/claims/groups"><AttributeValue>5f1c</AttributeValue><AttributeValue>77ab</AttributeValue></Attribute>'
        f'</AttributeStatement><AuthnStatement AuthnInstant="2026-12-16T00:00:00.000Z" SessionIndex="_d71a3a8e-9fcc-45b0-a2b8-1">'
        f"<AuthnContext><AuthnContextClassRef>urn:oasis:names:tc:SAML:2.0:ac:classes:Password</AuthnContextClassRef></AuthnContext>"
        f"</AuthnStatement></Assertion></samlp:Response>"
    )


def logout(signature="", request_id="_logout-1", name_id="alice"):
    """A LogoutRequest of the provider, signed at its root."""
    return (
        f'<samlp:LogoutRequest xmlns:samlp="{SAMLP}" xmlns:saml="{SAML}" ID="{request_id}" Version="2.0" '
        f'IssueInstant="2026-12-16T00:00:00Z" Destination="https://sealskin.test/api/auth/saml/slo">'
        f"<saml:Issuer>{IDP}</saml:Issuer>{signature}<saml:NameID>{name_id}</saml:NameID>"
        f"<samlp:SessionIndex>s-1</samlp:SessionIndex></samlp:LogoutRequest>"
    )


ASSERTION = f"./{{{SAML}}}Assertion/"


# --- the verification corpus ------------------------------------------------------------


def record(name, document, location, certs, note=""):
    """What the Python server makes of `document`'s signature at `location` against `certs`."""
    entry = {"name": name, "document": document, "location": "root" if location == "./" else "assertion", "certs": certs}
    if note:
        entry["note"] = note
    loaded = [CERTS[c] for c in certs]
    try:
        sso._verify_xml(document.encode(), location, loaded)
        signed = None
        for cert in loaded:
            try:
                signed = XMLVerifier().verify(
                    document.encode(), x509_cert=cert, expect_config=SignatureConfiguration(location=location)
                ).signed_data
                break
            except Exception:  # noqa: BLE001, S112
                continue
        entry["signed"] = signed.decode()
        entry["python"] = "ok"
    except sso.SignInError as exc:
        entry["python"] = "refused"
        entry["reason"] = str(exc)
    except Exception as exc:  # noqa: BLE001
        entry["python"] = f"error: {type(exc).__name__}"
        entry["reason"] = str(exc)[:200]
    if "Response" in document[:80]:
        try:
            response, assertion = sso._signed_assertion(document.encode(), {"certs": loaded})
            entry["assertion"] = {
                "status": response.find(f"{{{SAMLP}}}Status/{{{SAMLP}}}StatusCode").get("Value"),
                "destination": response.get("Destination"),
                "issuer": assertion.findtext(f"{{{SAML}}}Issuer"),
                "name_id": assertion.find(f"{{{SAML}}}Subject").findtext(f"{{{SAML}}}NameID"),
                "id": assertion.get("ID"),
            }
        except sso.SignInError as exc:
            entry["assertion"] = {"refused": exc.code, "reason": str(exc)}
        except Exception as exc:  # noqa: BLE001
            entry["assertion"] = {"error": type(exc).__name__}
    return entry


def xmlsec1_verdict(entry):
    """`xmlsec1 --verify` on the signature signxml reads, with the first certificate, or None without xmlsec1."""
    binary = shutil.which("xmlsec1")
    if not binary:
        return None
    with tempfile.TemporaryDirectory() as folder:
        document = os.path.join(folder, "doc.xml")
        pem = os.path.join(folder, "cert.pem")
        with open(document, "w", encoding="utf-8") as handle:
            handle.write(entry["document"])
        with open(pem, "wb") as handle:
            handle.write(CERTS[entry["certs"][0]].public_bytes(serialization.Encoding.PEM))
        root_path = "/*" if entry["location"] == "root" else "/*/*[local-name()='Assertion']"
        command = [
            binary, "--verify", "--lax-key-search", "--pubkey-cert-pem", pem, "--enabled-reference-uris", "empty,same-doc",
            "--id-attr:ID", "Response", "--id-attr:ID", "Assertion", "--id-attr:ID", "LogoutRequest",
            "--id-attr:ID", f"{SAMLP}:Response", "--id-attr:ID", f"{SAML}:Assertion",
            "--id-attr:ID", f"{SAMLP}:LogoutRequest", "--id-attr:Id", "Object",
            "--node-xpath", f"{root_path}/*[local-name()='Signature' and namespace-uri()='{DS}']",
            "--verification-gmt-time", NOW.strftime("%Y-%m-%d %H:%M:%S"),
            document,
        ]
        result = subprocess.run(command, capture_output=True, text=True, check=False, timeout=30)
        return "ok" if result.returncode == 0 else "refused"


def methods_corpus():
    """Each signature method, digest, and canonicalization over a Keycloak-shaped Response."""
    cases = []
    key_for = {"rsa": "rsa2048", "pss": "rsa2048", "dsa": "dsa", "hmac": "rsa2048"}
    for method, (_, family, _) in SIGNATURE_METHODS.items():
        curves = ["p256", "p384", "p521"] if family == "ecdsa" else [method.replace("ml-dsa-", "mldsa")] if family == "mldsa" else [key_for[family]]
        for key in curves:
            document = keycloak(signature=signature_xml("#ID_r1", method=method, cert=key))
            try:
                signed = sign(document, "./", key, method)
            except Exception as exc:  # noqa: BLE001
                print(f"cannot sign {method} with {key}: {exc}", file=sys.stderr)
                continue
            cases.append(record(f"method {method} {key}", signed, "./", [key]))
    for key, method in (("k256", "ecdsa-sha256"), ("p192", "ecdsa-sha256"), ("rsa1024", "rsa-sha256"), ("rsa1024", "rsa-sha384"),
                        ("rsa1024", "rsa-sha512"), ("rsa1024", "pss-sha256"), ("rsa3072", "rsa-sha256"), ("rsa4096", "pss-sha512"),
                        ("p256", "ecdsa-sha512"), ("p521", "ecdsa-sha256"), ("p384", "ecdsa-sha3-256"), ("rsa2048", "ecdsa-sha256"),
                        ("p256", "rsa-sha256")):
        document = keycloak(signature=signature_xml("#ID_r1", method=method, cert=key))
        try:
            signed = sign(document, "./", key, method)
        except Exception:  # noqa: BLE001
            signer = "p256" if SIGNATURE_METHODS[method][1] == "ecdsa" else "rsa2048"
            signed = sign(document, "./", signer, method)
        cases.append(record(f"key {key} {method}", signed, "./", [key]))
    for digest in DIGESTS:
        document = keycloak(signature=signature_xml("#ID_r1", digest=digest))
        cases.append(record(f"digest {digest}", sign(document, "./"), "./", ["rsa2048"]))
    for c14n in C14N:
        for transform in [None, *C14N]:
            if transform is not None and transform != c14n and RANDOM.random() < 0.6:
                continue
            transforms = (ENVELOPED,) if transform is None else (ENVELOPED, transform)
            document = keycloak(signature=signature_xml("#ID_r1", c14n=c14n, transforms=transforms))
            cases.append(record(f"c14n {c14n} transform {transform}", sign(document, "./", c14n=c14n), "./", ["rsa2048"]))
    for prefixes in ("xs", "#default saml", "samlp xs", ""):
        document = keycloak(signature=signature_xml("#ID_r1", transform_prefixes=prefixes))
        cases.append(record(f"transform prefix list {prefixes!r}", sign(document, "./"), "./", ["rsa2048"]))
        document = keycloak(signature=signature_xml("#ID_r1", c14n_prefixes=prefixes))
        cases.append(record(f"signed info prefix list {prefixes!r}", sign(document, "./", c14n_prefixes=prefixes), "./", ["rsa2048"]))
    return cases


def shapes_corpus():
    """Responses and logout requests as Keycloak, Okta, and Azure AD send them."""
    cases = []
    keycloak_signature = signature_xml("#ID_r1", prefix="dsig", key_info="keyname")
    cases.append(record("keycloak response signed", sign(keycloak(signature=keycloak_signature), "./"), "./", ["rsa2048"]))
    both = keycloak(signature=keycloak_signature, assertion_signature=signature_xml("#ID_a1", prefix="dsig", key_info="keyname"))
    both = sign(both, ASSERTION)
    both = sign(both, "./")
    cases.append(record("keycloak response and assertion signed", both, "./", ["rsa2048"]))
    only_assertion = sign(keycloak(assertion_signature=signature_xml("#ID_a1", prefix="dsig")), ASSERTION)
    cases.append(record("keycloak assertion signed", only_assertion, ASSERTION, ["rsa2048"]))
    okta_assertion = signature_xml("#id9381013", transform_prefixes="xs")
    okta_response = signature_xml("#id9381012", transform_prefixes="xs")
    signed = sign(okta(response_signature=okta_response, assertion_signature=okta_assertion), ASSERTION)
    signed = sign(signed, "./")
    cases.append(record("okta response and assertion signed", signed, "./", ["rsa2048"]))
    signed = sign(okta(assertion_signature=okta_assertion), ASSERTION)
    cases.append(record("okta assertion signed", signed, ASSERTION, ["rsa2048"]))
    azure_signature = signature_xml("#_d71a3a8e-9fcc-45b0-a2b8-1", prefix="")
    signed = sign(azure(assertion_signature=azure_signature), ASSERTION)
    cases.append(record("azure assertion signed", signed, ASSERTION, ["rsa2048"]))
    pretty = signed.replace("><", ">\n  <")
    cases.append(record("azure assertion signed, whitespace added after signing", pretty, ASSERTION, ["rsa2048"]))
    pretty = sign(azure(assertion_signature=azure_signature).replace("><", ">\n  <"), ASSERTION)
    cases.append(record("azure assertion signed with whitespace", pretty, ASSERTION, ["rsa2048"]))
    wrapped = signed.replace(signed[signed.index("<SignatureValue>") + 16 : signed.index("</SignatureValue>")], "\n".join(
        signed[signed.index("<SignatureValue>") + 16 : signed.index("</SignatureValue>")][i : i + 76]
        for i in range(0, 344, 76)
    ))
    cases.append(record("azure assertion signed, signature value wrapped at 76", wrapped, ASSERTION, ["rsa2048"]))
    signed = sign(logout(signature=signature_xml("#_logout-1")), "./")
    cases.append(record("logout request signed", signed, "./", ["rsa2048"]))
    signed = sign(logout(signature=signature_xml("#_logout-1", method="ecdsa-sha256", cert="p256")), "./", "p256", "ecdsa-sha256")
    cases.append(record("logout request signed by ecdsa", signed, "./", ["p256"]))
    return cases


def key_info_corpus():
    """Key info beside the configured certificate: ignored, matched, or a mismatch signxml refuses."""
    cases = []
    rsa_numbers = KEYS["rsa2048"].public_key().public_numbers()
    other_numbers = KEYS["other"].public_key().public_numbers()

    def b64int(value):
        return base64.b64encode(value.to_bytes((value.bit_length() + 7) // 8, "big")).decode()

    def rsa_value(numbers):
        return f"<ds:KeyValue><ds:RSAKeyValue><ds:Modulus>{b64int(numbers.n)}</ds:Modulus><ds:Exponent>{b64int(numbers.e)}</ds:Exponent></ds:RSAKeyValue></ds:KeyValue>"

    def ec_value(key, uri="urn:oid:1.2.840.10045.3.1.7"):
        point = key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
        return (
            f'<ds:KeyValue><dsig11:ECKeyValue xmlns:dsig11="{DSIG11}"><dsig11:NamedCurve URI="{uri}"/>'
            f"<dsig11:PublicKey>{base64.b64encode(point).decode()}</dsig11:PublicKey></dsig11:ECKeyValue></ds:KeyValue>"
        )

    def der_value(key):
        spki = key.public_key().public_bytes(serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)
        return f'<dsig11:DEREncodedKeyValue xmlns:dsig11="{DSIG11}">{base64.b64encode(spki).decode()}</dsig11:DEREncodedKeyValue>'

    variants = [
        ("none", "none", "rsa2048", "rsa-sha256"),
        ("keyvalue rsa matching", f"<ds:KeyInfo>{rsa_value(rsa_numbers)}</ds:KeyInfo>", "rsa2048", "rsa-sha256"),
        ("keyvalue rsa other key", f"<ds:KeyInfo>{rsa_value(other_numbers)}</ds:KeyInfo>", "rsa2048", "rsa-sha256"),
        ("keyvalue rsa with x509", f"<ds:KeyInfo><ds:X509Data><ds:X509Certificate>{der('rsa2048')}</ds:X509Certificate></ds:X509Data>{rsa_value(rsa_numbers)}</ds:KeyInfo>", "rsa2048", "rsa-sha256"),
        ("keyvalue rsa under pss", f"<ds:KeyInfo>{rsa_value(rsa_numbers)}</ds:KeyInfo>", "rsa2048", "pss-sha256"),
        ("keyvalue ec matching", f"<ds:KeyInfo>{ec_value(KEYS['p256'])}</ds:KeyInfo>", "p256", "ecdsa-sha256"),
        ("keyvalue ec other key", f"<ds:KeyInfo>{ec_value(ec.generate_private_key(ec.SECP256R1()))}</ds:KeyInfo>", "p256", "ecdsa-sha256"),
        ("keyvalue ec wrong curve name", f"<ds:KeyInfo>{ec_value(KEYS['p256'], 'urn:oid:1.3.132.0.34')}</ds:KeyInfo>", "p256", "ecdsa-sha256"),
        ("keyvalue ec unknown curve", f"<ds:KeyInfo>{ec_value(KEYS['p256'], 'urn:oid:1.2.3')}</ds:KeyInfo>", "p256", "ecdsa-sha256"),
        ("keyvalue rsa under ecdsa", f"<ds:KeyInfo>{rsa_value(rsa_numbers)}</ds:KeyInfo>", "p256", "ecdsa-sha256"),
        ("der key value matching", f"<ds:KeyInfo>{der_value(KEYS['rsa2048'])}</ds:KeyInfo>", "rsa2048", "rsa-sha256"),
        ("der key value other key", f"<ds:KeyInfo>{der_value(KEYS['other'])}</ds:KeyInfo>", "rsa2048", "rsa-sha256"),
        ("der key value ec matching", f"<ds:KeyInfo>{der_value(KEYS['p384'])}</ds:KeyInfo>", "p384", "ecdsa-sha384"),
        ("der key value under pss", f"<ds:KeyInfo>{der_value(KEYS['rsa2048'])}</ds:KeyInfo>", "rsa2048", "pss-sha256"),
        ("der key value mldsa matching", f"<ds:KeyInfo>{der_value(KEYS['mldsa65'])}</ds:KeyInfo>", "mldsa65", "ml-dsa-65"),
        ("x509 of another key", f"<ds:KeyInfo><ds:X509Data><ds:X509Certificate>{der('other')}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>", "rsa2048", "rsa-sha256"),
        ("key name only", "<ds:KeyInfo><ds:KeyName>other</ds:KeyName></ds:KeyInfo>", "rsa2048", "rsa-sha256"),
    ]
    for name, key_info, key, method in variants:
        document = keycloak(signature=signature_xml("#ID_r1", key_info=key_info, method=method, cert=key))
        cases.append(record(f"key info: {name}", sign(document, "./", key, method), "./", [key]))
    document = sign(keycloak(signature=signature_xml("#ID_r1")), "./")
    cases.append(record("certificate expired", document, "./", ["expired"]))
    cases.append(record("certificate not yet valid", document, "./", ["future"]))
    cases.append(record("certificate of another key", document, "./", ["other"]))
    cases.append(record("certificates: another, then the signer's", document, "./", ["other", "rsa2048"]))
    cases.append(record("certificates: expired copy of the key, then another", document, "./", ["expired", "other"]))
    cases.append(record("certificates: the signer's under an ecdsa one", document, "./", ["p256", "rsa2048"]))
    return cases


def structure_corpus():
    """Signatures whose structure signxml or its schema refuses, or reads in a way of its own."""
    cases = []
    base = keycloak(signature=signature_xml("#ID_r1"))
    signed = sign(base, "./")

    def mutate(name, old, new, resign=False, location="./", count=1):
        document = (base if resign else signed).replace(old, new, count)
        if resign:
            document = sign(document, location)
        cases.append(record(name, document, location, ["rsa2048"]))

    mutate("signature value with a stray character", "<ds:SignatureValue>", "<ds:SignatureValue>*")
    mutate("signature value with spaces", "<ds:SignatureValue>", "<ds:SignatureValue> ")
    mutate("signature value not base64 padded", "</ds:SignatureValue>", "A</ds:SignatureValue>")
    mutate("signature value empty", signed[signed.index("<ds:SignatureValue>") : signed.index("</ds:SignatureValue>")], "<ds:SignatureValue>")
    mutate("unknown signature element in key info", "<ds:X509Data>", "<ds:Unknown/><ds:X509Data>")
    mutate("foreign element in key info", "<ds:X509Data>", '<f:x xmlns:f="urn:f"/><ds:X509Data>')
    mutate("text in key info", "<ds:X509Data>", "text<ds:X509Data>")
    mutate("object after key info", "</ds:KeyInfo>", '</ds:KeyInfo><ds:Object Id="o1"><f:x xmlns:f="urn:f"/></ds:Object>')
    mutate("manifest in an object", "</ds:KeyInfo>", "</ds:KeyInfo><ds:Object><ds:Manifest><ds:Reference URI=\"#x\"><ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/><ds:DigestValue>AA==</ds:DigestValue></ds:Reference></ds:Manifest></ds:Object>")
    mutate("manifest elsewhere in the document", "<samlp:Status>", f'<ds:Manifest xmlns:ds="{DS}"/><samlp:Status>')
    mutate("unknown attribute on the signature", "<ds:Signature ", '<ds:Signature foo="bar" ')
    mutate("id attribute on the signature", "<ds:Signature ", '<ds:Signature Id="s1" ')
    mutate("bad id attribute on the signature", "<ds:Signature ", '<ds:Signature Id="1 2" ')
    mutate("key info after an object", "<ds:KeyInfo>", "<ds:Object/><ds:KeyInfo>")
    mutate("signature value text after it", "</ds:SignatureValue>", "</ds:SignatureValue>junk")
    mutate("x509 data empty", signed[signed.index("<ds:X509Data>") : signed.index("</ds:X509Data>")], "<ds:X509Data>")
    mutate("x509 serial not an integer", "</ds:X509Data>", "<ds:X509IssuerSerial><ds:X509IssuerName>x</ds:X509IssuerName><ds:X509SerialNumber>x1</ds:X509SerialNumber></ds:X509IssuerSerial></ds:X509Data>")
    mutate("signature with a tail of text", "<samlp:Status>", "tail<samlp:Status>")
    mutate("signature moved to the end", signed[signed.index("<ds:Signature") : signed.index("</ds:Signature>") + 15], "")
    for name, old, new in (
        ("reference with an unknown attribute", ' URI="#ID_r1"', ' URI="#ID_r1" foo="x"'),
        ("reference with a type", ' URI="#ID_r1"', ' URI="#ID_r1" Type="urn:t"'),
        ("reference with an id", ' URI="#ID_r1"', ' URI="#ID_r1" Id="ref1"'),
        ("reference without uri", ' URI="#ID_r1"', ""),
        ("reference to the whole document", ' URI="#ID_r1"', ' URI=""'),
        ("reference by xpointer", ' URI="#ID_r1"', ' URI="#xpointer(/)"'),
        ("reference outside the document", ' URI="#ID_r1"', ' URI="https://example.test/doc"'),
        ("reference to no element", ' URI="#ID_r1"', ' URI="#nothing"'),
        ("reference to the assertion", ' URI="#ID_r1"', ' URI="#ID_a1"'),
        ("transform by xpath", f'<ds:Transform Algorithm="{ENVELOPED}"/>', '<ds:Transform Algorithm="http://www.w3.org/TR/1999/REC-xpath-19991116"><ds:XPath>1</ds:XPath></ds:Transform>'),
        ("transform by base64", f'<ds:Transform Algorithm="{ENVELOPED}"/>', '<ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#base64"/>'),
        ("transform unknown", f'<ds:Transform Algorithm="{ENVELOPED}"/>', '<ds:Transform Algorithm="urn:unknown"/>'),
        ("transforms empty", signature_xml("#ID_r1")[signature_xml("#ID_r1").index("<ds:Transforms>") : signature_xml("#ID_r1").index("</ds:Transforms>") + 16], "<ds:Transforms></ds:Transforms>"),
        ("transforms absent", signature_xml("#ID_r1")[signature_xml("#ID_r1").index("<ds:Transforms>") : signature_xml("#ID_r1").index("</ds:Transforms>") + 16], ""),
        ("enveloped twice", f'<ds:Transform Algorithm="{ENVELOPED}"/>', f'<ds:Transform Algorithm="{ENVELOPED}"/><ds:Transform Algorithm="{ENVELOPED}"/>'),
        ("canonicalization twice", f'<ds:Transform Algorithm="{C14N["exc"]}"/>', f'<ds:Transform Algorithm="{C14N["exc"]}"/><ds:Transform Algorithm="{C14N["inc"]}"/>'),
        ("canonicalization before enveloped", f'<ds:Transform Algorithm="{ENVELOPED}"/><ds:Transform Algorithm="{C14N["exc"]}"/>', f'<ds:Transform Algorithm="{C14N["exc"]}"/><ds:Transform Algorithm="{ENVELOPED}"/>'),
        ("canonicalization only", f'<ds:Transform Algorithm="{ENVELOPED}"/>', ""),
        ("hmac output length on rsa", f'<ds:SignatureMethod Algorithm="{MORE}rsa-sha256"/>', f'<ds:SignatureMethod Algorithm="{MORE}rsa-sha256"><ds:HMACOutputLength>256</ds:HMACOutputLength></ds:SignatureMethod>'),
        ("signature context on rsa", f'<ds:SignatureMethod Algorithm="{MORE}rsa-sha256"/>', f'<ds:SignatureMethod Algorithm="{MORE}rsa-sha256"><m:SignatureContext xmlns:m="{MORE26}">AA==</m:SignatureContext></ds:SignatureMethod>'),
        ("unknown canonicalization", f'<ds:CanonicalizationMethod Algorithm="{C14N["exc"]}"/>', '<ds:CanonicalizationMethod Algorithm="http://www.w3.org/2010/xml-c14n2"/>'),
        ("unknown signature method", f'<ds:SignatureMethod Algorithm="{MORE}rsa-sha256"/>', '<ds:SignatureMethod Algorithm="urn:unknown"/>'),
        ("unknown digest", f'<ds:DigestMethod Algorithm="{DIGESTS["sha256"][0]}"/>', '<ds:DigestMethod Algorithm="urn:unknown"/>'),
        ("two references", None, None),
        ("unknown element in signed info", "</ds:SignedInfo>", "<ds:Unknown/></ds:SignedInfo>"),
        ("foreign element in signed info", "</ds:SignedInfo>", '<f:x xmlns:f="urn:f"/></ds:SignedInfo>'),
        ("comment in signed info", "<ds:SignatureMethod", "<!-- note --><ds:SignatureMethod"),
        ("inclusive namespaces in canonicalization method", f'<ds:CanonicalizationMethod Algorithm="{C14N["exc"]}"/>', f'<ds:CanonicalizationMethod Algorithm="{C14N["exc"]}"><ec:InclusiveNamespaces xmlns:ec="{EC_NS}" PrefixList="saml"/></ds:CanonicalizationMethod>'),
        ("foreign element in digest method", f'<ds:DigestMethod Algorithm="{DIGESTS["sha256"][0]}"/>', f'<ds:DigestMethod Algorithm="{DIGESTS["sha256"][0]}"><f:x xmlns:f="urn:f"/></ds:DigestMethod>'),
        ("text in digest method", f'<ds:DigestMethod Algorithm="{DIGESTS["sha256"][0]}"/>', f'<ds:DigestMethod Algorithm="{DIGESTS["sha256"][0]}">text</ds:DigestMethod>'),
    ):
        if old is None:
            document = keycloak(signature=signature_xml("#ID_r1", reference_count=2))
            cases.append(record(name, sign(document, "./"), "./", ["rsa2048"]))
            continue
        mutate(name, old, new, resign=True)
    with_comments = keycloak(signature=signature_xml("#ID_r1", c14n="exc#c")).replace("<ds:SignatureMethod", "<!-- note --><ds:SignatureMethod")
    cases.append(record("comment in signed info under exclusive with comments", sign(with_comments, "./", c14n="exc#c"), "./", ["rsa2048"]))
    dtd = '<!DOCTYPE r [<!ENTITY e "alice">]>' + signed
    cases.append(record("a document type", dtd, "./", ["rsa2048"]))
    entity = '<!DOCTYPE r [<!ENTITY e "alice">]>' + sign(keycloak(signature=signature_xml("#ID_r1"), name_id="x"), "./").replace(">x<", ">&e;<")
    cases.append(record("an entity in the name", entity, "./", ["rsa2048"]))
    cases.append(record("no signature", base.replace(signature_xml("#ID_r1"), ""), "./", ["rsa2048"]))
    cases.append(record("not xml", signed[:-5], "./", ["rsa2048"]))
    deep = sign(keycloak(signature=signature_xml("#ID_r1"), extra_assertion="<x>" * 250 + "</x>" * 250), "./")
    cases.append(record("nested 250 deep", deep, "./", ["rsa2048"]))
    try:
        deeper = sign(keycloak(signature=signature_xml("#ID_r1"), extra_assertion="<x>" * 260 + "</x>" * 260), "./")
    except Exception:  # noqa: BLE001
        deeper = keycloak(signature=signature_xml("#ID_r1"), extra_assertion="<x>" * 260 + "</x>" * 260)
    cases.append(record("nested 260 deep", deeper, "./", ["rsa2048"]))
    latin = sign(keycloak(signature=signature_xml("#ID_r1"), name_id="jürgen"), "./")
    cases.append(record("name outside ascii", latin, "./", ["rsa2048"]))
    cdata = sign(keycloak(signature=signature_xml("#ID_r1"), name_id="<![CDATA[a<b]]>"), "./")
    cases.append(record("name in cdata", cdata, "./", ["rsa2048"]))
    return cases


def wrapping_corpus(key="rsa2048", method="rsa-sha256", context=b"", label=""):
    """Signature wrapping: SAML Raider's XSW1-8 and the other ways a signed element is swapped for another.

    The signatures are `method`'s with `key` (an ML-DSA one under `context`), and
    each case's name starts with `label`.
    """
    cases = []
    children = f'<m:SignatureContext xmlns:m="{MORE26}">{base64.b64encode(context).decode()}</m:SignatureContext>' if context else ""

    def signature(uri, **options):
        return signature_xml(uri, method=method, cert=key, method_children=children, **options)

    def signed(document, location, **options):
        return sign(document, location, key, method, context=context, **options)

    def case(name, document, location, certs=None):
        return record(label + name, document, location, certs or [key])
    response_signature = signature("#ID_r1")
    signed_response = signed(keycloak(signature=response_signature), "./")
    assertion_signature = signature("#ID_a1")
    signed_assertion = signed(keycloak(assertion_signature=assertion_signature), ASSERTION)

    def text(element):
        return etree.tostring(element).decode()

    def evil(document):
        return document.replace(">alice<", ">mallory<")

    # XSW1: an evil Response, the signed original as a child of its Signature
    clone = etree.fromstring(signed_response.encode())
    clone.remove(clone.find(f"{{{DS}}}Signature"))
    attacker = etree.fromstring(evil(signed_response).encode())
    attacker.set("ID", "ID_evil")
    attacker_signature = attacker.find(f"{{{DS}}}Signature")
    attacker_signature.append(clone)
    cases.append(case("XSW1 evil response, original inside its signature", text(attacker), "./"))
    # XSW2: the same with the original before the signature, detached
    attacker = etree.fromstring(evil(signed_response).encode())
    attacker.set("ID", "ID_evil")
    attacker_signature = attacker.find(f"{{{DS}}}Signature")
    attacker_signature.addprevious(clone)
    cases.append(case("XSW2 evil response, original before its signature", text(attacker), "./"))
    # XSW3: an evil assertion before the signed one
    document = etree.fromstring(signed_assertion.encode())
    assertion = document.find(f"{{{SAML}}}Assertion")
    copy = etree.fromstring(evil(text(assertion)).encode())
    copy.remove(copy.find(f"{{{DS}}}Signature"))
    copy.set("ID", "ID_evil")
    assertion.addprevious(copy)
    cases.append(case("XSW3 evil assertion before the signed one", text(document), ASSERTION))
    # XSW4: the signed assertion inside an evil one
    document = etree.fromstring(signed_assertion.encode())
    assertion = document.find(f"{{{SAML}}}Assertion")
    copy = etree.fromstring(evil(text(assertion)).encode())
    copy.remove(copy.find(f"{{{DS}}}Signature"))
    copy.set("ID", "ID_evil")
    document.replace(assertion, copy)
    copy.append(assertion)
    cases.append(case("XSW4 signed assertion inside an evil one", text(document), ASSERTION))
    # XSW5: the evil assertion carries the signature, the original appended unsigned
    document = etree.fromstring(evil(signed_assertion).encode())
    original_assertion = etree.fromstring(signed_assertion.encode()).find(f"{{{SAML}}}Assertion")
    original_assertion.remove(original_assertion.find(f"{{{DS}}}Signature"))
    document.append(original_assertion)
    cases.append(case("XSW5 evil assertion signed, original appended", text(document), ASSERTION))
    # XSW6: the evil assertion carries the signature, the original inside it
    document = etree.fromstring(evil(signed_assertion).encode())
    original_assertion = etree.fromstring(signed_assertion.encode()).find(f"{{{SAML}}}Assertion")
    original_assertion.remove(original_assertion.find(f"{{{DS}}}Signature"))
    document.find(f"{{{SAML}}}Assertion").find(f"{{{DS}}}Signature").append(original_assertion)
    cases.append(case("XSW6 evil assertion signed, original inside its signature", text(document), ASSERTION))
    # XSW7: an Extensions element carrying an evil copy
    document = etree.fromstring(signed_assertion.encode())
    copy = etree.fromstring(evil(text(document.find(f"{{{SAML}}}Assertion"))).encode())
    copy.remove(copy.find(f"{{{DS}}}Signature"))
    extensions = etree.SubElement(document, f"{{{SAMLP}}}Extensions")
    extensions.append(copy)
    document.insert(1, extensions)
    cases.append(case("XSW7 evil copy in Extensions", text(document), ASSERTION))
    # XSW8: the original in an Object of the evil assertion's signature
    document = etree.fromstring(evil(signed_assertion).encode())
    original_assertion = etree.fromstring(signed_assertion.encode()).find(f"{{{SAML}}}Assertion")
    original_assertion.remove(original_assertion.find(f"{{{DS}}}Signature"))
    holder = etree.SubElement(document.find(f"{{{SAML}}}Assertion").find(f"{{{DS}}}Signature"), f"{{{DS}}}Object")
    holder.append(original_assertion)
    cases.append(case("XSW8 original in an Object of the evil signature", text(document), ASSERTION))
    # A second assertion beside the signed one
    document = etree.fromstring(signed_assertion.encode())
    copy = etree.fromstring(evil(text(document.find(f"{{{SAML}}}Assertion"))).encode())
    copy.remove(copy.find(f"{{{DS}}}Signature"))
    copy.set("ID", "ID_evil")
    document.append(copy)
    cases.append(case("a second assertion after the signed one", text(document), ASSERTION))
    # Duplicate IDs: the evil assertion takes the signed one's ID
    for attribute in ("ID", "Id", "id", "{urn:x}ID"):
        document = etree.fromstring(signed_response.encode())
        holder = etree.SubElement(document, f"{{{SAMLP}}}Extensions")
        decoy = etree.SubElement(holder, "decoy")
        decoy.set(attribute, "ID_r1")
        cases.append(case(f"a decoy with {attribute}=the signed ID", text(document), "./"))
    document = etree.fromstring(signed_assertion.encode())
    holder = etree.SubElement(document, f"{{{SAMLP}}}Extensions")
    decoy = etree.SubElement(holder, "decoy")
    decoy.set("ID", "ID_a1")
    cases.append(case("a decoy with the signed assertion's ID", text(document), ASSERTION))
    # Comment injection into the name: signed as one name, read as another where the comment splits the text
    injected = signed(keycloak(signature=signature("#ID_r1"), name_id="alice@example.test.evil.test"), "./")
    cases.append(case("comment injected into the name", injected.replace("alice@example.test.evil.test", "alice@example.test<!---->.evil.test"), "./"))
    injected = signed(keycloak(assertion_signature=signature("#ID_a1", c14n="exc#c", transforms=(ENVELOPED, "exc#c")), name_id="alice@example.test.evil.test"), ASSERTION, c14n="exc#c")
    cases.append(case("comment injected into the name under with-comments", injected.replace("alice@example.test.evil.test", "alice@example.test<!---->.evil.test"), ASSERTION))
    injected = signed(keycloak(assertion_signature=signature("#ID_a1"), name_id="alice@example.test.evil.test"), ASSERTION)
    cases.append(case("processing instruction injected into the name", injected.replace("alice@example.test.evil.test", "alice@example.test<?x?>.evil.test"), ASSERTION))
    # A stripped signature, the wrong certificate, a digest mismatch, a signature value changed
    stripped = signed_response.replace(signed_response[signed_response.index("<ds:Signature") : signed_response.index("</ds:Signature>") + 15], "")
    cases.append(case("signature stripped", stripped, "./"))
    cases.append(case("signature stripped, assertion location", stripped, ASSERTION))
    cases.append(case("wrong certificate", signed_response, "./", ["other"]))
    cases.append(case("digest mismatch: the name changed", evil(signed_response), "./"))
    cases.append(case("digest mismatch: the assertion's name changed", evil(signed_assertion), ASSERTION))
    value = signed_response[signed_response.index("<ds:SignatureValue>") + 19 : signed_response.index("</ds:SignatureValue>")]
    flipped = value[:10] + ("A" if value[10] != "A" else "B") + value[11:]
    cases.append(case("signature value changed", signed_response.replace(value, flipped), "./"))
    # The response signature pointing at the assertion, or the assertion's at the whole document
    to_assertion = signed(keycloak(signature=signature("#ID_a1")), "./")
    cases.append(case("response signature covers the assertion only", to_assertion, "./"))
    whole = signed(keycloak(assertion_signature=signature("")), ASSERTION)
    cases.append(case("assertion signature covers the whole document", whole, ASSERTION))
    # Two assertions, and an encrypted one
    two = signed_assertion.replace("</samlp:Response>", f'<saml:Assertion ID="ID_a2" Version="2.0"><saml:Issuer>{IDP}</saml:Issuer></saml:Assertion></samlp:Response>')
    cases.append(case("two assertions", two, ASSERTION))
    encrypted = signed_response.replace("</samlp:Response>", "<saml:EncryptedAssertion/></samlp:Response>")
    cases.append(case("an encrypted assertion beside", encrypted, "./"))
    # Logout: a signature over an inner element, or of another document
    inner = signed(logout(signature=signature("#n1")).replace("<saml:NameID>", '<saml:NameID ID="n1">'), "./")
    cases.append(case("logout signature over the name only", inner, "./"))
    return cases


def mldsa_corpus():
    """ML-DSA signatures under a SignatureContext: signed with it, without it, or with another one, and wrapped."""
    cases = []

    def context_xml(text, prefix="m"):
        return f'<{prefix}:SignatureContext xmlns:{prefix}="{MORE26}">{text}</{prefix}:SignatureContext>'

    def signed_with(name, context_text, context, level="65", children=None, cert=None, shape=keycloak):
        method = f"ml-dsa-{level}"
        key = f"mldsa{level}"
        children = context_xml(context_text) if children is None and context_text is not None else children or ""
        document = shape(signature=signature_xml("#ID_r1", method=method, cert=cert or key, method_children=children))
        cases.append(record(name, sign(document, "./", key, method, context=context), "./", [cert or key]))

    for level in ("44", "65", "87"):
        signed_with(f"ml-dsa-{level} under a context", base64.b64encode(b"sealskin").decode(), b"sealskin", level)
        signed_with(f"ml-dsa-{level} under a context it does not carry", None, b"sealskin", level)
        signed_with(f"ml-dsa-{level} without the context it carries", base64.b64encode(b"sealskin").decode(), b"", level)
    longest = bytes(range(255))
    signed_with("context of 255 bytes", base64.b64encode(longest).decode(), longest)
    signed_with("context of 256 bytes", base64.b64encode(longest + b"x").decode(), longest)
    signed_with("context empty element", "", b"")
    signed_with("context of whitespace", " \n\t", b"")
    wrapped = base64.b64encode(bytes(range(120))).decode()
    signed_with("context wrapped over lines", "\n".join(wrapped[i : i + 76] for i in range(0, len(wrapped), 76)), bytes(range(120)))
    signed_with("context with inner spaces", "c2Vh bHNr aW4=", b"sealskin")
    signed_with("context without its padding", "c2VhbHNraW4", b"sealskin")
    signed_with("context with a stray character", "c2VhbHNr*aW4=", b"sealskin")
    signed_with("context with non-zero trailing bits", "AB==", b"\0")
    signed_with("context with non-zero trailing bits under one pad", "AAB=", b"\0\0")
    signed_with("context with padding inside", "AA==AA==", b"\0\0")
    signed_with("context changed after signing", base64.b64encode(b"other").decode(), b"sealskin")
    signed_with("context twice", None, b"sealskin", children=context_xml("c2VhbHNraW4=") * 2)
    signed_with("context with a comment inside", "c2Vh<!-- x -->bHNraW4=", b"sealskin")
    signed_with("context with an element inside", 'c2Vh<m:x xmlns:m="urn:x"/>bHNraW4=', b"sealskin")
    signed_with("context in the signature namespace", None, b"sealskin", children="<ds:SignatureContext>c2VhbHNraW4=</ds:SignatureContext>")
    signed_with("context in another namespace", None, b"sealskin", children='<m:SignatureContext xmlns:m="urn:x">c2VhbHNraW4=</m:SignatureContext>')
    signed_with("context with the default namespace", None, b"sealskin", children=f'<SignatureContext xmlns="{MORE26}">c2VhbHNraW4=</SignatureContext>')
    signed_with("context after an hmac output length", None, b"sealskin", children=f"<ds:HMACOutputLength>256</ds:HMACOutputLength>{context_xml('c2VhbHNraW4=')}")
    signed_with("context under a key of another level", base64.b64encode(b"sealskin").decode(), b"sealskin", cert="mldsa44")
    signed_with("context, logout request", base64.b64encode(b"sealskin").decode(), b"sealskin", shape=lambda signature: logout(signature=signature.replace('"#ID_r1"', '"#_logout-1"')))
    both = okta(
        response_signature=signature_xml("#id9381012", method="ml-dsa-87", cert="mldsa87", method_children=context_xml("b2t0YQ==")),
        assertion_signature=signature_xml("#id9381013", method="ml-dsa-44", cert="mldsa44", method_children=context_xml("YXNzZXJ0aW9u")),
    )
    both = sign(both, ASSERTION, "mldsa44", "ml-dsa-44", context=b"assertion")
    cases.append(record("context, okta response and assertion signed", sign(both, "./", "mldsa87", "ml-dsa-87", context=b"okta"), "./", ["mldsa87"]))
    return cases + wrapping_corpus("mldsa65", "ml-dsa-65", b"sealskin", "ml-dsa-65 under a context: ")


FIXTURES = {
    "c14n": c14n_corpus,
    "base64": base64_corpus,
    "verify": lambda: verification(methods_corpus() + shapes_corpus() + key_info_corpus() + structure_corpus() + wrapping_corpus()),
    "verify-mldsa": lambda: verification(mldsa_corpus()),
}


def verification(corpus):
    """The verification fixture of `corpus`: its cases, xmlsec1's verdicts where it is installed, and the certificates."""
    for entry in corpus:
        verdict = xmlsec1_verdict(entry)
        if verdict is not None:
            entry["xmlsec1"] = verdict
    used = sorted({name for entry in corpus for name in entry["certs"]})
    return {"now": NOW.isoformat(), "certs": {name: der(name) for name in used}, "cases": corpus}


def main():
    """Write the fixtures named on the command line, or all of them."""
    os.makedirs(HERE, exist_ok=True)
    for name in sys.argv[1:] or FIXTURES:
        value = FIXTURES[name]()
        path = f"{name}.json"
        with open(os.path.join(HERE, path), "w", encoding="utf-8") as handle:
            json.dump(value, handle, ensure_ascii=False, separators=(",", ":"))
            handle.write("\n")
        print(name, len(value) if isinstance(value, list) else len(value["cases"]))


if __name__ == "__main__":
    main()
