"""Exercise write-only ACLs and authentication on the isolated loopback listener."""

from pathlib import Path

from confluent_kafka import Consumer, KafkaError, Producer, TopicPartition

config = {
    "bootstrap.servers": "127.0.0.1:19093",
    "security.protocol": "SASL_PLAINTEXT",
    "sasl.mechanism": "SCRAM-SHA-512",
    "sasl.username": "incus-lab-a",
    "sasl.password": Path("password").read_text().strip(),
    "allow.auto.create.topics": False,
}
producer = Producer({**config, "message.timeout.ms": 10000, "acks": "all"})
results = []
for topic in "health resources storage backup deployment operations inventory".split():
    producer.produce(
        f"incus.{topic}.v1", b"{}", key=b"fixture",
        on_delivery=lambda error, msg: results.append(error),
    )
assert producer.flush(15) == 0 and results == [None] * 7, results
print("PASS all seven topics accepted authenticated writes")

consumer = Consumer({**config, "group.id": "denied", "enable.auto.commit": False})
try:
    consumer.assign([TopicPartition("incus.health.v1", 0, 0)])
    # Group authorization can arrive before the direct partition fetch.
    for _ in range(3):
        message = consumer.poll(10)
        assert message is not None, "fetch timed out"
        error = message.error()
        assert error is not None, "producer read a record"
        if error.code() == KafkaError.TOPIC_AUTHORIZATION_FAILED:
            break
        assert error.code() == KafkaError.GROUP_AUTHORIZATION_FAILED, error
    else:
        raise AssertionError("no explicit topic read denial")
finally:
    consumer.close()
print("PASS authenticated producer denied read access")

errors = []
denied = Producer({
    **config,
    "sasl.password": "incorrect",
    "error_cb": lambda err: errors.append(err.code()),
    "message.timeout.ms": 5000,
})
denied.produce("incus.health.v1", b"unauthorized", key=b"denied")
assert denied.flush(10) == 0 and KafkaError._AUTHENTICATION in errors, errors
print("PASS wrong password denied")
