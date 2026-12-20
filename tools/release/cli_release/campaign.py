"""Source qualification for independent campaign jobs, retry and artifact integrity."""
from xml.etree import ElementTree

from .runner import require


def cases(suite):
    with suite.case("campaign") as c:
        c.write("suite.toml", "schema_version = 1\n"
                "[[jobs]]\nid='ok'\ndeck='ok.cir'\n"
                "[[jobs]]\nid='test'\ndeck='test.cir'\n")
        c.write("ok.cir", "rail\n.include rail.inc\nR1 x 0 1k\n.op\n.end\n")
        c.write("rail.inc", "V1 x 0 1\n")
        c.write("test.cir", "test\nV1 x 0 2\nR1 x 0 1k\n.op\n"
                ".assert rail expr='V(x)' max=1 level=error\n.end\n")

        def submit(folder, prior=None, exit_code=0):
            command = f"campaign suite.toml -o {folder} -j 2"
            if prior:
                command += f" --retry {prior}/campaign.json"
            c.invoke(command, exit_code, reason="campaign" if exit_code else None)
            receipt = c.document(c.read(f"{folder}/campaign.json"), "rspice.campaign")
            require(receipt["schema_version"] == 1 and receipt["accepted"] == (exit_code == 0),
                    "wrong campaign verdict")
            xml = ElementTree.fromstring(c.read(f"{folder}/junit.xml"))
            cases = xml.findall("testcase")
            jobs = receipt["jobs"]
            require([entry.attrib["name"] for entry in cases] == [job["id"] for job in jobs]
                    == ["ok", "test"], "missing, duplicate or unordered campaign job")
            require([entry.find("failure") is not None for entry in cases]
                    == [job["exit_code"] != 0 for job in jobs], "wrong job-level JUnit verdict")
            return [job["status"] for job in jobs]

        require(submit("a", exit_code=3) == ["passed", "failed"], "wrong independent verdicts")
        c.replace("test.cir", "max=1", "max=3")
        require(submit("b", "a") == ["reused", "passed"], "unchanged success reran")
        c.replace("rail.inc", "0 1", "0 3")
        require(submit("c", "b") == ["passed", "reused"], "changed dependency was reused")
        c.write("c/ok/result.json", "stale")
        require(submit("d", "c", 65) == ["failed", "reused"], "stale success accepted")
