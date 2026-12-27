"""Runs Emptiness on the tasks of a benchmark with Harbor, <https://docs.harborframework.com>.

Build the programs for Linux first, with scripts/build-linux.sh. Then, in the root of this repository:

    export AI_GATEWAY_API_KEY=...    # or DEEPSEEK_API_KEY with -m deepseek-flash, OPENAI_API_KEY with -m gpt-6.2-sol
    PYTHONPATH=scripts uvx --python 3.12 harbor run -a harbor_agent:Emptiness \\
        -m deepseek/deepseek-v4.1-flash-1017 --effort max -d frontier-harness-eval/frontier-harness-eval-lite

`-i '*/fix-git'` picks a task, `-k 4` runs each of them four times. The containers run on this computer, or at Runta with
RUNTA_TOKEN set, `uvx --from 'harbor[runta]'` and `-e runta`. The results are in `jobs`, with every session, and
`harbor view jobs` shows them step by step.

Any other server that speaks the Claude Messages format will do too: set EMPTINESS_SERVER_URL and
EMPTINESS_SERVER_API_KEY, and for its model EMPTINESS_SERVER_WINDOW and EMPTINESS_SERVER_MAX_TOKENS. The name of the model
is what follows -m.

`--ak budget=3` ends each trial when it has cost three dollars.
`--ak prompt_template_path=scripts/arena_rules.md.j2` tells the model the rules of FrontierHarness Arena.
"""

import json
import mimetypes
import shlex
from datetime import datetime, timezone
from pathlib import Path

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent, CliFlag, with_prompt_template
from harbor.models.task.task import Task
from harbor.models.trial.config import TrialConfig
from harbor.models.trajectories import Trajectory

PROGRAMS = Path(__file__).resolve().parent.parent / "target" / "linux"
# More than the model is shown of an output, which is 32,000 bytes: the record has all that the model saw.
LONGEST_TEXT = 40_000
# What the start of the program takes of the agent's time.
START = 10
OWN = "EMPTINESS_SERVER"
SERVERS = {"AI_GATEWAY": "Vercel AI Gateway", "DEEPSEEK": "DeepSeek", "OPENAI": "OpenAI", "ANTHROPIC": "Anthropic"}


class Emptiness(BaseInstalledAgent):
    capabilities = AgentCapabilities(reasoning_effort=True, atif=True)
    CLI_FLAGS = [CliFlag("reasoning_effort", "--effort"), CliFlag("budget", "--budget")]

    @staticmethod
    def name():
        return "emptiness"

    def get_version_command(self):
        return "emptiness --version"

    def parse_version(self, stdout):
        return stdout.split()[-1]

    async def install(self, environment):
        machine = await self.exec_as_root(environment, "uname -m")
        program = "/usr/local/bin/emptiness"
        await environment.upload_file(PROGRAMS / f"emptiness-{machine.stdout.strip()}", program)
        await self.exec_as_root(environment, f"chmod 755 {program}")

    @with_prompt_template
    async def run(self, instruction, environment, context):
        logs = self.environment_logs_dir
        # The session is written where Harbor collects it, so that it is there after a timeout too.
        folders = f"~/.emptiness {logs}/trace {logs}/sessions"
        prepare = f"mkdir -p {folders} && ln -sfn {logs}/trace {logs}/sessions ~/.emptiness/"
        # From a file: on the command line, `pkill -f` with a name out of the task would end this program too.
        task = self.logs_dir / "task.md"
        task.write_text(instruction)
        task.chmod(0o644)
        await environment.upload_file(task, "/tmp/emptiness-task.md")
        command = f"emptiness {self.arguments()} </tmp/emptiness-task.md"
        await self.exec_as_agent(
            environment, f"{prepare} && {command} 2>&1 | tee {logs}/answer.txt", env=self.sign_in()
        )

    def arguments(self):
        # The container is the sandbox.
        arguments = f"-p --yolo --model {shlex.quote(self.model_name)} {self.build_cli_flags()}"
        if limit := self.time_limit():
            arguments += f" --time-limit {int(limit) - START}s"
        return arguments

    def time_limit(self):
        """The seconds that Harbor gives the agent for this task, worked out as Harbor does it, if they can be known."""
        try:
            trial = TrialConfig.model_validate_json((self.logs_dir.parent / "config.json").read_text())
            task = Task(trial.task.get_local_path())
        except (OSError, ValueError):
            return None
        seconds = trial.agent.override_timeout_sec or task.config.agent.timeout_sec
        multiplier = trial.agent_timeout_multiplier
        if seconds is None:
            return None
        multiplier = trial.timeout_multiplier if multiplier is None else multiplier
        return min(seconds, trial.agent.max_timeout_sec or seconds) * multiplier

    def sign_in(self):
        """The key and the server of the model's provider, and of no other."""
        ends = ("API_KEY", "URL", "WINDOW", "MAX_TOKENS") if self.owner() == OWN else ("API_KEY", "BASE_URL")
        values = {f"{self.owner()}_{end}": self._get_env(f"{self.owner()}_{end}") for end in ends}
        if self.owner() == OWN:
            values[f"{OWN}_MODEL"] = self.model_name
        return {name: value for name, value in values.items() if value}

    def owner(self):
        if self._get_env(f"{OWN}_URL"):
            return OWN
        if "/" in self.model_name:
            return "AI_GATEWAY"
        lines = {"deepseek": "DEEPSEEK", "gpt": "OPENAI"}
        return next((owner for name, owner in lines.items() if name in self.model_name), "ANTHROPIC")

    def server(self):
        if self.owner() == OWN:
            return self._get_env(f"{OWN}_URL")
        return self._get_env(f"{self.owner()}_BASE_URL") or SERVERS[self.owner()]

    def populate_context_post_run(self, context):
        # Not `splitlines`: it also splits at characters such as U+2028, which stand in the JSON as they are.
        journals = [path.read_text().split("\n") for path in self.logs_dir.glob("trace/*/journal.jsonl")]
        records = [json.loads(line) for journal in journals for line in journal if line.endswith("}")]
        rounds = [record for record in records if record["kind"] == "round"]
        # Every request that was answered: the rounds, and the summaries the harness asked for when the context was full.
        requests = [record for record in records if record["kind"] in ("round", "summary")]
        total = {key: sum(r["usage"][key] for r in requests) for key in ("input", "cache_read", "cache_write", "output")}
        context.n_input_tokens = total["input"] + total["cache_read"] + total["cache_write"]
        context.n_cache_tokens = total["cache_read"]
        context.n_output_tokens = total["output"]
        # Not only these: replies that broke off and keeping the cache during long commands are paid for as well.
        metas = [json.loads(path.read_text()) for path in self.logs_dir.glob("sessions/*/.state/meta.json")]
        context.cost_usd = max(sum(r["cost"] for r in requests), sum(meta.get("cost", 0) for meta in metas))
        context.metadata = {"rounds": len(rounds), "summaries": len(requests) - len(rounds)}
        if steps := self.steps(records):
            agent = {
                "name": self.name(),
                "version": self.version() or "unknown",
                "model_name": self.model_name,
                "tool_definitions": [definition(r["tool"]) for r in records if r.get("tool")] or None,
                "extra": {
                    "server": self.server(),
                    "served_by": sorted({r["served_by"] for r in requests if r.get("served_by")}),
                    "arguments": self.arguments(),
                },
            }
            metrics = {
                "total_prompt_tokens": context.n_input_tokens,
                "total_cached_tokens": context.n_cache_tokens,
                "total_completion_tokens": context.n_output_tokens,
                "total_cost_usd": context.cost_usd,
                "total_steps": len(steps),
            }
            session = next(self.logs_dir.glob("trace/*")).name
            record = {"session_id": session, "agent": agent, "steps": steps, "final_metrics": metrics}
            trajectory = Trajectory.model_validate(record)
            (self.logs_dir / "trajectory.json").write_text(json.dumps(trajectory.to_json_dict(), ensure_ascii=False))

    def steps(self, records):
        """What happened, the way Harbor shows it: a step for every message of the person and every answered request."""
        steps, thoughts, said, reply = [], [], [], None

        def add(record, **step):
            at = datetime.fromtimestamp(record["at"], timezone.utc).isoformat()
            steps.append({"step_id": len(steps) + 1, "timestamp": at, **step})

        for meta in self.logs_dir.glob("sessions/*/.state/meta.json"):
            add(records[0], source="system", message=json.loads(meta.read_text())["prompt"])
        for record in records:
            match record["kind"]:
                case "message":
                    add(record, source="user", message=record["text"])
                    reply = None
                case "note" if reply:  # The model reads it with the results of its commands.
                    reply.setdefault("observation", {"results": []})["results"].append({"content": record["text"]})
                case "note":
                    add(record, source="system", message=record["text"])
                case "thought":
                    thoughts.append(record["text"])
                case "update" | "answer":
                    said.append(record["text"])
                case "round":
                    words = {"message": "\n\n".join(said), "reasoning_content": "\n\n".join(thoughts) or None}
                    add(record, **self.request(record), **words)
                    reply, thoughts, said = steps[-1], [], []
                case "summary":  # The work goes on from the reply before it.
                    add(record, **self.request(record), message="Asked by the harness for a summary of the context.")
                case "command":
                    calls = reply.setdefault("tool_calls", [])
                    call = f"{reply['step_id']}.{len(calls) + 1}"
                    arguments = {key: record[key] for key in ("command", "description")}
                    calls.append({"tool_call_id": call, "function_name": "bash", "arguments": arguments})
                    results = reply.setdefault("observation", {"results": []})["results"]
                    results.append({"source_call_id": call, "content": self.with_pictures(record)})
                    # The model did not see these, so they belong to no call.
                    changes = [f"{c['kind']} {c['path']}\n{shortened(c['patch'])}" for c in record.get("changes", [])]
                    results.extend({"content": change, "extra": {"seen_by_model": False}} for change in changes)
                case "edited":
                    before, after = (
                        f"{record['edit'][f'messages_{when}']} messages, {record['edit'][f'tokens_{when}']} tokens"
                        for when in ("before", "after")
                    )
                    add(record, source="system", message=f"{edited(record)}: {before} -> {after}", extra=record)
                    if summary := record["edit"].get("summary"):
                        steps[-1]["message"] += f"\n\n{summary}"
                case "edit_refused" | "missed" | "retried" | "stopped":
                    add(record, source="system", message=f"{record['kind']}: {record.get('why', '')}", extra=record)
        return steps

    def request(self, record):
        """What an answered request took, and who answered it."""
        usage = record["usage"]
        return {
            "source": "agent",
            "model_name": record.get("model"),  # The one that answered, by the server's account.
            "reasoning_effort": self._resolved_flags.get("reasoning_effort"),
            "llm_call_count": 1,
            "metrics": {
                "prompt_tokens": sum(usage[key] for key in ("input", "cache_read", "cache_write")),
                "cached_tokens": usage["cache_read"],
                "completion_tokens": usage["output"],
                "cost_usd": record["cost"],
            },
            "extra": {key: record[key] for key in ("id", "served_by") if record.get(key)} or None,
        }

    def with_pictures(self, command):
        """What a command printed, and the pictures the model looked at with it."""
        text, parts = self.output(command), []
        for picture in command.get("pictures", []):
            # Such as ~/.emptiness/sessions/<id>/images/1.png. Harbor looks for it beside the trajectory.
            path = Path("sessions", *Path(picture).parts[-3:])
            kind = mimetypes.guess_type(path)[0]
            if kind and (self.logs_dir / path).is_file():
                parts.append({"type": "image", "source": {"media_type": kind, "path": str(path)}})
        return [{"type": "text", "text": text}, *parts] if parts else text

    def output(self, command):
        """How a command ended and what it printed, without the middle if that is long."""
        # Such as ~/.emptiness/sessions/<id>/outputs/r0001_1.txt.
        file = self.logs_dir.joinpath("sessions", *Path(command.get("output") or "-").parts[-3:])
        text = file.read_text(errors="replace") if file.is_file() else "\n".join(command.get("last", []))
        return f"[{command['result']}, {command['seconds']:.1f}s]\n{shortened(text)}"


def edited(record):
    """Who changed the context, and how: what the harness does is not the model's doing."""
    if record["edit"].get("summary"):
        return "The harness put a summary that the model wrote in the place of older messages"
    if record["edit"].get("forced"):
        return "The harness took old outputs, commands and thoughts out of the context by rule"
    return "The person edited the context" if record.get("by_person") else "The model edited its context"


def definition(tool):
    """The tool in the form that Harbor expects."""
    about = {"name": tool["name"], "description": tool["description"], "parameters": tool["input_schema"]}
    return {"type": "function", "function": about}


def shortened(text):
    if len(text) <= LONGEST_TEXT:
        return text
    return text[: LONGEST_TEXT // 2] + "\n…\n" + text[-LONGEST_TEXT // 2 :]
