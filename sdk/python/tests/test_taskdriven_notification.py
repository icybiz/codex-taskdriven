from openai_codex.generated.v2_all import (
    ServerNotification,
    TurnModelUpdatedServerNotification,
)


def test_turn_model_updated_server_notification_roundtrip() -> None:
    notification = {
        "method": "turn/model/updated",
        "emittedAtMs": 123,
        "params": {
            "threadId": "thread-1",
            "turnId": "turn-1",
            "model": "gpt-6.1-sol",
            "effort": "medium",
            "sequence": 2,
        },
    }
    parsed = ServerNotification.model_validate(notification)
    assert isinstance(parsed.root, TurnModelUpdatedServerNotification)
    assert parsed.model_dump(mode="json", by_alias=True) == notification
