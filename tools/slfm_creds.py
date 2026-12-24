"""Create a slfm credentials file, prompting for the password (masked, never echoed).

    python tools/slfm_creds.py --user "First Last"
    python tools/slfm_creds.py --name opensim --uri http://grid.example:9000/ --user "First Last"

Output: %LOCALAPPDATA%\\hermes\\slfm\\<name>.json  with {"uri", "user", "pass"} (mode 0600).
"""
from __future__ import annotations

import argparse
import getpass
import json
import os
import sys
from pathlib import Path

AGNI = "https://login.agni.lindenlab.com/cgi-bin/login.cgi"


def main() -> int:
    ap = argparse.ArgumentParser(description="Create a slfm credentials file")
    ap.add_argument("--name", default="default", help="file stem (default -> default.json)")
    ap.add_argument("--uri", default=AGNI, help=f"grid login URI (default: SL Agni {AGNI})")
    ap.add_argument("--user", required=True, help='avatar name "First Last" (exactly as you log in)')
    ap.add_argument(
        "--out-dir",
        default=str(Path(os.environ.get("LOCALAPPDATA", "")) / "hermes" / "slfm"),
        help="output directory (default: %%LOCALAPPDATA%%\\hermes\\slfm)",
    )
    ap.add_argument("--pass-stdin", action="store_true", help="read the password from one stdin line (automation)")
    args = ap.parse_args()

    if " " not in args.user.strip():
        print('user must be "First Last" (with the space)', file=sys.stderr)
        return 2

    if args.pass_stdin:
        pw = sys.stdin.readline().rstrip("\r\n")
    else:
        pw = getpass.getpass("Second Life password: ")
        again = getpass.getpass("Repeat password: ")
        if pw != again:
            print("passwords do not match", file=sys.stderr)
            return 2
    if not pw:
        print("empty password", file=sys.stderr)
        return 2

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / f"{args.name}.json"
    payload = {"uri": args.uri, "user": " ".join(args.user.split()), "pass": pw}
    path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
    try:
        os.chmod(path, 0o600)
    except OSError:
        pass
    print(f"wrote {path} ({path.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
