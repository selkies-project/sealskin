"""Write what pydantic and FastAPI answer to bodies a model refuses, for the Rust server's tests.

`validation/pydantic.json` holds, for each input to the model `M` below, the model's dump or
`str(ValidationError)` with its `errors()`; `validation/fastapi.json` holds what a FastAPI route
answers to raw bodies and query strings. Run from the repository root with the server's Python:
`python crates/sealskin/tests/fixtures/write_validation.py`.
"""

import json
import os
import warnings
from typing import Any, Literal, Optional

from fastapi import FastAPI
from pydantic import BaseModel, Field, ValidationError, field_validator

warnings.simplefilter("ignore")
from fastapi.testclient import TestClient  # noqa: E402

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "validation")


class Inner(BaseModel):
    """A nested model."""

    a: int


class M(BaseModel):
    """One field of each kind and constraint the Rust server's `form` takes."""

    s: str = Field(default="xy", min_length=2, max_length=4, pattern=r"^[a-z]+$")
    b: bool = True
    i: int = 0
    f: float = 0.0
    t: list[str] = []
    d: dict[str, Any] = {}
    any: Any = None
    lit: Literal["guided", "dockerfile"] = "guided"
    o: Optional[str] = None
    n: Optional[Inner] = None
    ns: list[Inner] = Field(default=[], max_length=2)
    g: float = Field(default=1, gt=0, le=10)
    gi: int = Field(default=1, gt=-2, le=1000)
    v: str = "ok"
    r: str

    @field_validator("v")
    @classmethod
    def _v(cls, value: str) -> str:
        if value == "bad":
            raise ValueError("no bad v")
        return value


VALUES = [None, True, False, 0, 1, 2, -1, 1.0, 0.5, 1.5, 3.0, 1e16, 1e-5, 12345678901234567, "", " ", "x", "ab", "A",
          "toolong", "yes", "No", "on", "OFF", "t", "y", "1", "0", "2", " 3 ", "+3", "-3", "3.0", "3.5", "1e3", "nan",
          "inf", "1_000", "0x10", " 1.5 ", "guided", "magic", [], [1], ["a"], ["a", 1, None], {}, {"a": 1}, {"a": "1"},
          {"a": 1.5}, {"b": 1}, [{"a": 1}], [{"a": 1}, 1, {}], [{"a": 1}] * 3, "bad", "a'b\"c\n\x01é\xa0​",
          "q'", 'q"', "\\", "x" * 60, {"k": [1.5, 1e16, 1e-5, True, None, "q'"]}, {"long": "y" * 80}]
FIELDS = ["s", "b", "i", "f", "t", "d", "any", "lit", "o", "n", "ns", "g", "gi", "v", "r"]


def dumped(model):
    """The model's dump; a number JSON cannot hold, as a marker."""
    out = model.model_dump(mode="json")
    return {k: ("<<not finite>>" if isinstance(v, float) and v != v or v in (float("inf"), float("-inf")) else v) for k, v in out.items()}


def plain(errors):
    """Errors as FastAPI's `jsonable_encoder` writes them: an exception in a context is `{}`."""
    out = []
    for error in errors:
        error = dict(error)
        if "ctx" in error:
            error["ctx"] = {k: ({} if isinstance(v, Exception) else v) for k, v in error["ctx"].items()}
        error["loc"] = list(error["loc"])
        out.append(error)
    return out


cases = []
for field in FIELDS:
    for value in VALUES:
        body = {"r": "r", field: value}
        try:
            cases.append({"body": body, "ok": dumped(M(**body))})
        except ValidationError as exc:
            cases.append({"body": body, "str": str(exc), "errors": plain(exc.errors(include_url=False))})
for body in [{}, {"r": "r", "s": "A", "b": "maybe", "n": {}}, {"r": "r", "ns": [1, {"a": "x"}]}]:
    try:
        cases.append({"body": body, "ok": dumped(M(**body))})
    except ValidationError as exc:
        cases.append({"body": body, "str": str(exc), "errors": plain(exc.errors(include_url=False))})

app = FastAPI()


class K(BaseModel):
    """A route's body."""

    key: str = Field(max_length=5)


@app.post("/k")
def _k(body: K) -> dict:
    return {"key": body.key}


@app.post("/q")
def _q(storage: bool = False, n: int = 0, name: str = "") -> dict:
    return {"storage": storage, "n": n, "name": name}


client = TestClient(app, raise_server_exceptions=False)
routes = []
BODIES = ["{", "", " ", "[1,", '{"key":"a",}', "nul", '{"key":"a"} x', '{"key": "a\\x"}', '{"key": "a\\u12"}',
          '{"key": "a\n"}', '{"key" "a"}', '{"key": "a"', '{"key": "abc', "[]", '"s"', "1", "null", '{"key": 1}',
          '{"key": "abcdefgh"}', "{}", '{"key": "a"}', ' {"key": "a"} ', '{"key":"a","key":"b"}', "[1 2]", '{"a" : 1, }',
          "tru", "01", "-", "1.", '"\\ud800"', "{'key': 'a'}", "﻿{}"]
for body in BODIES:
    for media in ["application/json", "application/vnd.x+json", "text/plain", None]:
        headers = {"content-type": media} if media else {}
        answer = client.post("/k", content=body.encode("utf-8"), headers=headers)
        routes.append({"path": "/k", "body": body, "content_type": media, "status": answer.status_code, "answer": answer.text})
for query in ["storage=%ZZ", "storage=yes&storage=no", "storage=", "storage", "n=1&n=x", "n=+3", "n=%203", "storage=On",
              "n=3.0", "n=1e3", "name=a%00b", "name=%C3%A9", "name=%E9", "name=a+b", "storage=1&n=2&name=x&extra=1"]:
    answer = client.post("/q?" + query)
    routes.append({"path": "/q?" + query, "status": answer.status_code, "answer": answer.text})

os.makedirs(HERE, exist_ok=True)
for name, data in (("pydantic.json", cases), ("fastapi.json", routes)):
    with open(os.path.join(HERE, name), "w", encoding="utf-8") as handle:
        json.dump(data, handle, indent=1, ensure_ascii=False)
        handle.write("\n")
print(len(cases), len(routes))
