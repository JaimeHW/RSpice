"""A split, a sparse resume and a complete merge of one seeded population."""
import statistics

from .runner import decode, digest, near, require


def cases(suite):
    with suite.case("mc_continue") as c:
        c.write("deck.cir", "split\n.param r=1k\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.end\n")

        def flags(name, start=7, count=12):
            return (f"--isolated run deck.cir --monte-carlo {count} --mc-start {start} --seed 77 "
                    f"--mc-param r --mc-distribution uniform --mc-spread 0.1 --save V(out) "
                    f"--mc-checkpoint {name}.bin -f json -o {name}.json --summary -")

        def batch(name, start=7, count=12, extra="", restored=0):
            doc = c.json(flags(name, start, count) + " " + extra, "rspice.run.summary")
            spec = doc["reproducibility"]["monte_carlo_checkpoint"]
            progress = doc["monte_carlo_progress"]
            require(doc["accepted"] and spec["seed"] == 77 and spec["first_trial"] == start
                    and progress["new"] == count - restored and progress["restored"] == restored
                    and progress["completed"] == count and progress["pending"] == 0
                    and progress["sha256"] == digest(c.path / f"{name}.bin"),
                    "wrong trial lineage or checkpoint")
            pop = decode(c.read(f"{name}.json"))["payload"]
            require(pop["successfulTrialIndices"] == list(range(start, start + count)),
                    "missing, duplicate or renumbered trials")
            return pop

        whole = batch("whole")
        head = batch("head", 7, 5)
        tail = batch("tail", 12, 7)
        stats, = whole["statistics"]
        samples = stats["samples"]
        require(stats["name"].upper() == "V(OUT)" and min(samples) < max(samples)
                and samples == head["statistics"][0]["samples"] + tail["statistics"][0]["samples"],
                "split trial values differ")
        near(stats["mean"], statistics.mean(samples))
        near(stats["standardDeviation"], statistics.stdev(samples))
        require(batch("resume", extra="--mc-resume tail.bin", restored=7) == whole,
                "sparse resume changed the population")
        require(batch("pool", extra="--mc-resume tail.bin --mc-resume head.bin --mc-merge-only",
                      restored=12) == whole, "complete merge changed the population")
        previous = digest(c.path / "head.bin")
        restore = flags("head") + " --mc-resume head.bin"
        c.invoke(restore + " --mc-merge-only", 65, reason="incomplete")
        c.invoke(restore + " --mc-resume head.bin", 65, reason="duplicate")
        c.invoke(restore.replace("uniform", "gaussian"), 65, reason="population")
        require(digest(c.path / "head.bin") == previous, "invalid restore replaced valid checkpoint")
