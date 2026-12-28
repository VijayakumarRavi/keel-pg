"""Forgejo only. Test each local candidate, then promote immutable registry digests."""
import json
import os
import re
import subprocess
import sys
from pathlib import Path


def run(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, **kwargs)


def digest(tag):
    result = subprocess.run(["docker", "buildx", "imagetools", "inspect", tag],
                            text=True, capture_output=True)
    if result.returncode:
        if re.search("manifest unknown|not found|MANIFEST_UNKNOWN", result.stderr):
            return None
        raise RuntimeError(result.stderr)
    match = re.search(r"^Digest:\s+(sha256:[0-9a-f]{64})$", result.stdout, re.M)
    if not match:
        raise RuntimeError(f"Missing digest for {tag}")
    return tag.rsplit(":", 1)[0] + "@" + match[1]


def promote(updates):
    previous = {tag: digest(tag) for tag in updates}
    print("Previous digests", json.dumps(previous), flush=True)
    changed = []
    try:
        for tag, source in updates.items():
            changed.append(tag)
            run("docker", "buildx", "imagetools", "create", "-t", tag, source)
            if digest(tag) != source:
                raise RuntimeError(f"Digest mismatch for {tag}")
    except BaseException:
        for tag in reversed(changed):
            if previous[tag]:
                subprocess.run(["docker", "buildx", "imagetools", "create",
                                "-t", tag, previous[tag]], check=False)
            try:
                restored = digest(tag) == previous[tag]
            except (RuntimeError, OSError):
                restored = False
            if not restored:
                print(f"Manual rollback required for {tag} to {previous[tag]}", file=sys.stderr)
        raise


def release(sha):
    if not re.fullmatch("[a-f0-9]{40}", sha):
        raise ValueError("Expected full commit SHA")
    targets = json.loads(run("docker", "buildx", "bake", "-f", "docker-bake.hcl",
                             "--print", stdout=subprocess.PIPE).stdout)["target"]
    if not targets:
        raise RuntimeError("Empty release matrix")
    updates = {}
    Path("sbom").mkdir(exist_ok=True)
    for name, target in targets.items():
        tags = target["tags"]
        version = tags[0] + "-" + sha
        source = digest(version)
        if not source:
            candidates = []
            for platform in target["platforms"]:
                arch = platform.split("/")[1]
                image = version + "-" + arch
                run("docker", "buildx", "bake", "-f", "docker-bake.hcl", name,
                    "--set", f"{name}.platform={platform}", "--set", f"{name}.tags={image}",
                    "--set", f"{name}.labels.org.opencontainers.image.revision={sha}",
                    "--provenance=false", "--load")
                run(sys.executable, "tests/drills.py", "Compatibility",
                    env=dict(os.environ, KEEL_TEST_IMAGE=image, DOCKER_DEFAULT_PLATFORM=platform))
                scan = ["trivy", "image", "--image-src", "docker", "--scanners", "vuln"]
                run(*scan, "--format", "cyclonedx", "--output", f"sbom/{name}-{arch}.json", image)
                run(*scan, "--ignore-unfixed", "--severity", "HIGH,CRITICAL", "--exit-code", "1", image)
                run("docker", "push", image)
                candidate = digest(image)
                if not candidate:
                    raise RuntimeError(f"Missing candidate {image}")
                candidates.append(candidate)
            run("docker", "buildx", "imagetools", "create", "-t", version, *candidates)
            source = digest(version)
            if not source:
                raise RuntimeError(f"Missing release {version}")
        updates.update(dict.fromkeys(tags, source))
    promote(updates)


if __name__ == "__main__":
    release(sys.argv[1])
