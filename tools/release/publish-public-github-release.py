"""Stage OR promote one separately reviewed public Windows successor. Never overwrite."""
from __future__ import annotations

import argparse
import importlib
import os
from pathlib import Path
import sys

if __name__ == "__main__":
    script = Path(__file__).resolve()
    sys.path[:0] = [str(script.parent), str(script.parents[2])]

public = importlib.import_module("verify-public-github-release")


def run(args):
    publisher, require = public.publisher, public.require
    evidence = public.release_path(args.evidence, (".validation",))
    require(evidence.parent.is_dir() and publisher.sha(args.require_online_from),
            "an existing evidence parent and one approved source build ID are required")
    if args.stage_reviewed_draft:
        require(not evidence.exists() and args.draft_receipt_sha256 is None,
                "staging requires a fresh evidence directory; never replay a previous attempt")
    else:
        require(args.publish_verified_draft and publisher.sha(args.draft_receipt_sha256)
                and evidence.is_dir() and not (evidence / "publish-intent.json").exists(),
                "promotion requires an unconsumed draft receipt and its reviewed digest")
        receipt = publisher.read_file(evidence / "draft-receipt.json", 256 * 1024, args.draft_receipt_sha256)

    with public.verified_release(args.plan, args.plan_sha256, args.minisign, args.minisign_sha256) as verified:
        report, plan, prior, assets, files = verified
        require(plan["schema_version"] == 4, "the historical public plan is read-only")
        require(report["online_from"]["build_id"] == args.require_online_from,
                "wrong predecessor for the requested public release")
        history = report["machine_history"]
        if args.publish_verified_draft:
            require(receipt.get("public_predecessor") == prior and receipt.get("plan_sha256") == args.plan_sha256
                    and receipt.get("machine_history") == history,
                    "not the approved public draft for this plan")
        api = publisher.GitHub(publisher.existing_publisher_token(args.credential_manager))
        if args.stage_reviewed_draft:
            evidence.mkdir()
            return publisher.stage_draft(api, plan, assets, files, args.plan_sha256, evidence,
                                         public_predecessor=prior, machine_history=history)
        return publisher.publish_verified(api, plan, assets, receipt, args.plan_sha256, evidence,
                                          public_predecessor=prior, machine_history=history)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--stage-reviewed-draft", action="store_true")
    mode.add_argument("--publish-verified-draft", action="store_true")
    for name in ("plan", "evidence", "credential-manager", "minisign"):
        parser.add_argument("--" + name, type=Path, required=True)
    for name in ("plan-sha256", "minisign-sha256", "require-online-from"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--draft-receipt-sha256")
    args = parser.parse_args(argv)
    try:
        public.require(os.name == "nt", "public release requires Windows pinned file handles")
        release_id = run(args)
    except ValueError as error:
        parser.exit(2, f"Public release stopped: {error}\n")
    except (OSError, KeyError, TypeError, AttributeError):
        parser.exit(2, "Public release stopped: inspect local and remote evidence before proceeding.\n")
    state = "Verified public-repository draft (not published)" if args.stage_reviewed_draft else "Published public release"
    print(f"{state} {release_id}. Installed-client acceptance is separate.")


if __name__ == "__main__":
    main()
