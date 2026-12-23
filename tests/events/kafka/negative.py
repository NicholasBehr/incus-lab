"""Only for the isolated Kafka fixture, with its dedicated unauthorized client."""

import socket
import ssl
import sys
from pathlib import Path

from confluent_kafka import KafkaError, Producer

directory = Path(sys.argv[1])
host = (directory / "hostname").read_text().strip()
ca = directory / "ca.pem"
context = ssl.create_default_context(cafile=ca)
with socket.create_connection((host, 9092), timeout=5) as conn:
    try:
        with context.wrap_socket(conn, server_hostname=host) as tls:
            # A TLS 1.3 server can send the rejection after the client's handshake.
            tls.recv(1)
    except ssl.SSLError as error:
        if error.reason not in (
            "TLSV13_ALERT_CERTIFICATE_REQUIRED",
            "SSLV3_ALERT_BAD_CERTIFICATE",
            "SSLV3_ALERT_HANDSHAKE_FAILURE",
        ):
            raise
        print("PASS rejected missing client certificate", error.reason)
    else:
        raise SystemExit("missing client certificate did not trigger TLS alert")
producer = Producer(
    {
        "bootstrap.servers": f"{host}:9092",
        "security.protocol": "ssl",
        "ssl.ca.location": str(ca),
        "ssl.key.location": str(directory / "denied.key"),
        "ssl.certificate.location": str(directory / "denied.pem"),
        "allow.auto.create.topics": False,
        "message.timeout.ms": 10000,
    }
)
errors = []
producer.produce(
    "incus.health.v1",
    b"unauthorized",
    on_delivery=lambda err, msg: errors.append(err),
)
assert producer.flush(12) == 0
assert (
    len(errors) == 1
    and errors[0]
    and errors[0].code() == KafkaError.TOPIC_AUTHORIZATION_FAILED
), errors
print("PASS denied unauthorized client", errors[0])
