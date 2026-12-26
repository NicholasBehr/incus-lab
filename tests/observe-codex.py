#!/usr/bin/env python3
"""Synthetic Codex app-server peer for a disposable T3 watch lab. No inference."""

import json
import sys
import time
import uuid
from pathlib import Path

if not Path("/root/fixture-watch").is_file():
    sys.exit("Synthetic VM only")

if "--version" in sys.argv:
    print("codex-cli 0.160.0")
    sys.exit()


def emit(**fields):
    print(json.dumps({"jsonrpc": "2.0", **fields}), flush=True)


for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method", "")
    params = msg.get("params", {})
    result = {}
    if not method:
        Path("/tmp/fixture-answered").touch()
        continue
    if method == "initialize":
        result = dict(
            userAgent="codex/0.160.0",
            codexHome="/tmp",
            platformFamily="unix",
            platformOs="linux",
        )
    elif method == "account/read":
        result = dict(account={"type": "apiKey"}, requiresOpenaiAuth=False)
    elif method in ("skills/list", "model/list"):
        result = {"data": []}
    elif method in ("thread/start", "thread/resume"):
        thread = params.get("threadId") or str(uuid.uuid4())
        cwd = params.get("cwd") or "/tmp"
        now = int(time.time())
        result = dict(
            thread=dict(
                id=thread,
                sessionId=thread,
                extra=None,
                forkedFromId=None,
                parentThreadId=None,
                projectId=None,
                threadSource=None,
                agentNickname=None,
                agentRole=None,
                gitInfo=None,
                name=None,
                preview="",
                ephemeral=False,
                historyMode="legacy",
                modelProvider="openai",
                createdAt=now,
                updatedAt=now,
                recencyAt=now,
                status={"type": "idle"},
                path="/tmp/mock.jsonl",
                cwd=cwd,
                cliVersion="0.160.0",
                source="vscode",
                canAcceptDirectInput=True,
                turns=[],
            ),
            model="gpt-5.6-sol",
            serviceTier="default",
            activePermissionProfile=None,
            multiAgentMode="explicitRequestOnly",
            modelProvider="openai",
            cwd=cwd,
            runtimeWorkspaceRoots=[cwd],
            instructionSources=[],
            approvalPolicy="on-request",
            approvalsReviewer="auto_review",
            sandbox=dict(
                type="workspaceWrite",
                writableRoots=[],
                networkAccess=False,
                excludeTmpdirEnvVar=False,
                excludeSlashTmp=False,
            ),
            reasoningEffort="high",
        )
    elif method == "thread/unsubscribe":
        result = {"status": "unsubscribed"}
    elif method == "turn/start":
        thread = params["threadId"]
        turn = dict(
            id=str(uuid.uuid4()),
            items=[],
            itemsView="notLoaded",
            status="inProgress",
            error=None,
            startedAt=None,
            completedAt=None,
            durationMs=None,
        )
        emit(id=msg["id"], result={"turn": turn})
        event = dict(threadId=thread, turn=turn)
        emit(method="turn/started", params=event)
        text = params["input"][-1].get("text", "")
        with open("/tmp/fixture-runs", "a") as out:
            print(thread, "watch" if "Incus watch" in text else "turn", file=out)
        time.sleep(0.45)
        req = dict(threadId=thread, turnId=turn["id"], itemId="fixture")
        if text.endswith("fixture-question"):
            emit(
                id=900,
                method="item/tool/requestUserInput",
                params=dict(
                    req,
                    isBlocking=True,
                    questions=[
                        dict(
                            id="test", header="Test", question="Continue?", options=None
                        )
                    ],
                ),
            )
            continue
        if text.endswith("fixture-approval"):
            emit(
                id=901,
                method="item/commandExecution/requestApproval",
                params=dict(
                    req, startedAtMs=int(time.time() * 1000), command="true", cwd=cwd
                ),
            )
            continue
        if text.endswith("fixture-busy"):
            time.sleep(8)
        turn["status"] = "completed"
        emit(method="turn/completed", params=event)
        continue
    emit(id=msg["id"], result=result)
