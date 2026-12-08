"""The node's ML-DSA peer certificate: issued beside the ECDSA one, served first, and only where Caddy can load it.

A post-quantum signature on the nodes' TLS needs a Caddy built with Go 1.27, which loads an ML-DSA
key; an older one refuses its whole configuration, and as a client of a node that serves only
ML-DSA it fails every handshake. So the node issues the key whatever its Caddy, serves the
certificate only once Caddy loads it, and keeps serving the ECDSA certificate after it, which every
other client takes. These tests hold the issuing and the publishing; `test_tls_groups.py` holds the
handshakes against a real Caddy.
"""

import os

from cryptography import x509
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, mldsa

from app import cluster

TEMPLATE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "app", "Caddyfile.tpl")



def test_the_key_is_issued_once_and_served_only_once_caddy_loads_it(monkeypatch):
    cert_path, key_path = cluster.pq_certificate_paths()
    assert cluster._ensure_pq_certificate() == ""
    issued = open(cert_path, encoding="utf-8").read()
    # Go parses an ML-DSA private key only as its seed: the expanded key a CLI writes by default is refused.
    der = serialization.load_pem_private_key(open(key_path, "rb").read(), None).private_bytes(
        serialization.Encoding.DER, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    )
    assert len(der) < 100
    monkeypatch.setattr(cluster, "_caddy_loads", lambda *_paths: True)
    assert cluster._ensure_pq_certificate() == issued
    certificate = x509.load_pem_x509_certificate(issued.encode())
    assert isinstance(certificate.public_key(), mldsa.MLDSA65PublicKey)
    assert certificate.subject.rfc4514_string() == f"CN={cluster.PEER_NAME}"
    assert certificate.extensions.get_extension_for_class(x509.SubjectAlternativeName).value.get_values_for_type(x509.DNSName) == [cluster.PEER_NAME]


def test_the_node_publishes_both_certificates_once_caddy_loads_the_key(monkeypatch):
    ecdsa = cluster._ensure_peer_certificate()
    assert cluster.own_peer_certificates() == ecdsa.strip() + "\n"
    assert cluster.pq_tls_line() == ""
    monkeypatch.setattr(cluster, "_caddy_loads", lambda *_paths: True)
    monkeypatch.setattr(cluster, "_pq_certificate", cluster._ensure_pq_certificate())
    published = x509.load_pem_x509_certificates(cluster.own_peer_certificates().encode())
    assert isinstance(published[0].public_key(), ec.EllipticCurvePublicKey)
    assert isinstance(published[1].public_key(), mldsa.MLDSA65PublicKey)
    cert_path, key_path = cluster.pq_certificate_paths()
    assert cluster.pq_tls_line() == f"tls {cert_path} {key_path}"


def test_the_ml_dsa_certificate_is_listed_before_the_ecdsa_one_in_the_peer_site():
    with open(TEMPLATE, encoding="utf-8") as handle:
        template = handle.read()
    site = template[template.index("https://:{{PEER_PORT}} {"):]
    assert site.index("{{PEER_PQ_TLS}}") < site.index("tls {{PEER_CERT_PATH}} {{PEER_KEY_PATH}}")
