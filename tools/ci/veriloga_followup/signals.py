"""Independent analytic gains and the December 16 replay."""

import cmath
import math
from math import atan2, cos, cosh, exp, hypot, pi, sin, tanh

from .models import AC, NOISE


def calculus(emit):
    def source(expr):
        body = "I(y)<+" + expr + ";"
        if expr == "sqrt(t)":
            body = "t=V(a);t=0.0;" + body
        return f"module dut(a,y); inout a,y; electrical a,y; parameter real p=1.001; real t; analog begin {body} end endmodule\n"

    cases = [
        ("tanh.scale", "tanh(20.0+V(a)*1e16)-1.0", 0.0, 1e16 / math.cosh(20.0) ** 2),
        ("tanh.control", "-2.0/(exp(2.0*(20.0+V(a)*1e16))+1.0)", 0.0, 1e16 / math.cosh(20.0) ** 2),
        (
            "tanh.ddx",
            "1e16*ddx(tanh(20.0+V(a)),V(a))",
            0.0,
            -2.0e16 * math.tanh(20.0) / math.cosh(20.0) ** 2,
        ),
        (
            "tanh.ddx.control",
            "1e16/(cosh(20.0+V(a))*cosh(20.0+V(a)))",
            0.0,
            -2.0e16 * math.tanh(20.0) / math.cosh(20.0) ** 2,
        ),
        ("sqrt.overwritten", "sqrt(t)", 0.0, 0),
        ("sqrt.constantmax", "V(a)+sqrt(max(p-2.0,0.0))", 0.0, 1),
        ("sqrt.constantternary", "V(a)+sqrt(p>2.0?p-2.0:0.0)", 0.0, 1),
        ("sqrt.constantcontrol", "V(a)+sqrt(0.0)", 0.0, 1),
        ("exponent.parameter", "pow(abs(V(a)),p)", 0.0, 0),
        ("exponent.literal", "pow(abs(V(a)),1.001)", 0.0, 0),
        ("exponent.live", "pow(abs(V(a)),1.001+V(a))", 0.0, 0),
        ("exponent.control", "pow(abs(V(a)),p)", 1.0, 1.001),
        ("flat.max", "sqrt(max(V(a)-1.0,0.0))", 0.0, 0),
        ("flat.ternary", "sqrt(V(a)>1.0?V(a)-1.0:0.0)", 0.0, 0),
        ("flat.control", "V(a)>1.0?sqrt(V(a)-1.0):0.0", 0.0, 0),
        ("flat.hypot", "hypot(max(V(a)-1.0,0.0),0.0)", 0.0, 0),
        ("flat.acosh", "acosh(max(V(a)-1.0,0.0)+1.0)", 0.0, 0),
        ("flat.asin", "asin(1.0-max(V(a)-1.0,0.0))", 0.0, 0),
        ("flat.acos", "acos(1.0-max(V(a)-1.0,0.0))", 0.0, 0),
        ("log.huge", "log((1.25+V(a))*1e308)", 0.0, 0.8 / math.log(10.0)),
        ("log.control", "308.0+log(1.25+V(a))", 0.0, 0.8 / math.log(10.0)),
        ("ln.tiny", "ln((1.25+V(a))*1e-309)", 0.0, 0.8),
        ("ln.control", "ln(1.25+V(a))+ln(1e-309)", 0.0, 0.8),
        ("power.huge", "ddx(pow((1.25+V(a))*1e307,0.5)/sqrt(1e307),V(a))", 0.0, -0.25 / 1.25**1.5),
        ("power.control", "ddx(sqrt(1.25+V(a)),V(a))", 0.0, -0.25 / 1.25**1.5),
    ]
    dc_cases = [
        ("dc.exponent", "ddx(pow(abs(V(a)),p),V(a))", 0.0, 0),
        ("dc.literal", "ddx(pow(abs(V(a)),1.001),V(a))", 0.0, 0),
        ("dc.tanh", "1e16*ddx(tanh(20.0+V(a)),V(a))", 0.0, 1e16 / math.cosh(20.0) ** 2),
        ("dc.tanh.control", "1e16/(cosh(20.0+V(a))*cosh(20.0+V(a)))", 0.0, 1e16 / math.cosh(20.0) ** 2),
    ]

    for name, expr, bias, want in dc_cases + cases:
        dc = name.startswith("dc.")
        category = name.removeprefix("dc.").split(".")[0]
        task = {
            "exponent": "D1",
            "literal": "D1",
            "flat": "D2",
            "sqrt": "D3",
            "tanh": "D4",
            "log": "D5",
            "ln": "D5",
            "power": "D5",
        }[category]
        # The one-ohm load inverts device current and transconductance.
        emit(
            "calculus",
            "cli",
            name,
            task,
            "V(y) DC" if dc else "V(y) real at 1,10 Hz with Im=0",
            [-want] if dc else [-want, 0, -want, 0],
            source=source(expr),
            kind="op" if dc else "ac",
            nodes="a y",
            setup=f"Va a 0 DC {bias} AC 1\nR1 y 0 1",
            analysis=".op" if dc else AC,
            signal="V(Y)",
        )
        for route in ("vm", "native"):
            # A DC ddx observation checks only the requested derivative. Its
            # own Jacobian may be singular at zero even when ddx is finite.
            emit(
                "calculus",
                route,
                name,
                task,
                "output" if dc else "jacobian_and_AC",
                [want] if dc else [want, want, 0, want, 0],
                source=source(expr),
                kind="output" if dc else "jacobian",
                bias=bias,
            )


def dynamic(emit):
    s = 2j * pi

    def add(label, expr, dc, slope, pre="", v=0.0):
        src = f"module dut(a,y); inout a,y; electrical a,y; parameter real p=1.001; real t; analog begin {pre} I(y)<+{expr}; end endmodule"
        for route in ("vm", "native"):
            emit(
                "dynamic",
                route,
                label,
                "H0",
                "value,AC at 1 Hz",
                [dc, slope.real, slope.imag],
                source=src,
                bias=v,
                kind="dynamic",
            )

    for label, expr, dc, dx in [
        ("ddt", "ddt(V(a))", 0, s),
        ("idt", "idt(V(a),0.5)", 0.5, 1 / s),
        ("delay", "absdelay(V(a),0.1)", 1, cmath.exp(-s * 0.1)),
        ("laplace", "laplace_nd(V(a),{2.0},{1.0,0.2})", 2, 2 / (1 + s * 0.2)),
        ("direct", "V(a)", 1, 1),
        ("tanh", "tanh(V(a))", tanh(1), 1 / cosh(1) ** 2),
        ("zero", "0.0", 0, 0),
    ]:
        for var in [False, True]:
            inner = "t" if var else "(" + expr + ")"
            pre = "t=" + expr + ";" if var else ""
            for name, e, x, g in [
                ("ddt", "ddt(@)", 0, s * dx),
                ("ddtsq", "ddt(@*@)", 0, s * (2 * dc * dx)),
                ("idt", "idt(@,2.0)", 2, dx / s),
                ("idtmod", "idtmod(@,2.0,1.5,0.0)", 0.5, dx / s),
                ("delay", "absdelay(@,0.2)", dc, dx * cmath.exp(-s * 0.2)),
                ("laplace", "laplace_nd(@,{1.0},{1.0,0.2})", dc, dx / (1 + s * 0.2)),
                ("powersq", "pow(@,2.0)", dc**2, 2 * dc * dx),
                ("mult", "@*@", dc**2, 2 * dc * dx),
                ("sine", "sin(@)", sin(dc), cos(dc) * dx),
                ("sineplus", "sin(@+V(a))", sin(dc + 1), cos(dc + 1) * (dx + 1)),
                ("mulddt", "@*ddt(V(a))", 0, s * dc),
                ("mulidt", "@*idt(V(a),2.0)", dc * 2, dx * 2 + dc / s),
                ("idtmul", "idt(@*V(a),2.0)", 2, (dx + dc) / s),
                ("addidt", "@+idt(V(a),2.0)", dc + 2, dx + 1 / s),
                ("div", "V(a)/(2.0+@)", 1 / (2 + dc), 1 / (2 + dc) - dx / (2 + dc) ** 2),
                ("atan2", "atan2(@,V(a))", atan2(dc, 1), (dx - dc) / (1 + dc * dc)),
                ("hypot", "hypot(@,V(a))", hypot(dc, 1), (dx * dc + 1) / hypot(dc, 1)),
                ("avgg", "(V(a)>0.0?@*V(a):0.0)", dc, dx + dc),
                ("limexp", "limexp(@)", exp(dc), exp(dc) * dx),
                ("table", '$table_model(@,"-2 0;5 14")', 4 + 2 * dc, 2 * dx),
            ]:
                if name == "avgg" and not var and label in ("ddt", "idt", "delay", "laplace"):
                    continue  # would place a stateful operator inside a dynamic conditional
                add(
                    "dyn." + label + "." + name + str(int(var)), e.replace("@", inner), x, g, pre, v=1.0
                )


def signal(emit, suite, name, body, gain, decl):
    source = (
        f"module dut(a,y); inout a,y; electrical a,y; {decl}\nanalog begin\n {body}\nend\nendmodule\n"
    )
    noise = suite == "noise"
    expected = []
    for hz in (1, 10):
        value = gain(2j * math.pi * hz) if callable(gain) else gain
        expected.extend([abs(value)] if noise else [value.real, value.imag])
    emit(
        suite,
        "cli",
        name,
        "S2" if noise else "H0",
        "onoise at 1,10 Hz" if noise else "AC gain at 1,10 Hz",
        expected,
        source=source,
        kind="noise" if noise else "ac",
        nodes="a y",
        setup="Va a 0 dc 2 ac 1\nRy y 0 1k",
        analysis=NOISE if noise else AC,
        signal="V(Y)",
    )


def transfers(emit):
    for tag, expr, expected in [
        ("dc", "V(a)", 1),
        ("multi", "V(a)+V(a)", 2),
        ("cap", "ddt(V(a))", lambda s: s),
        ("multicap", "V(a)*ddt(V(a))", lambda s: 2 * s),
        ("idt", "idt(V(a),0)", lambda s: 1 / s),
        ("delay", "absdelay(V(a),0.125)", lambda s: cmath.exp(-s * 0.125)),
        ("filter", "laplace_nd(V(a),{1},{1,0.1})", lambda s: 1 / (1 + 0.1 * s)),
        ("drive", 'ac_stim("ac",2,1)', 2 * cmath.exp(1j)),
        ("mag", 'ac_stim("ac",V(a),V(a))', 2 * cmath.exp(2j)),
        ("phase", 'ac_stim("ac",1,1)+ac_stim("ac",3,-1)', cmath.exp(1j) + 3 * cmath.exp(-1j)),
        ("nonlin", "V(a)*V(a)", 4),
        ("ddx", "ddx(V(a)*V(a),V(a))", 2),
    ]:
        for case, body in [
            ("direct", "V(y)<+@;"),
            ("through_current", "I(y)<+ -0.001*(@);"),
            ("through_probe", "I(yy)<+ -0.001*(@); V(z)<+I(yy);"),
            ("reassign", "b=@;V(y)<+b; b=3;"),
            ("prior", "b=@;c=b;b=3;V(y)<+c;"),
            ("switch", "b=@;if(V(a)>1) V(yy)<+b; else I(yy)<+0;"),
            ("switch2", "b=@;I(yy)<+1;if(V(a)>1) V(yy)<+b;"),
            ("switch3", "b=@;V(yy)<+b;if(V(a)<1) I(yy)<+1;"),
            ("switch4", "b=@;if(V(a)>1) I(yy)<+ -0.001*b; else V(yy)<+0;"),
            ("switch5", "b=@;if(V(a)>1) V(y)<+b;"),
            ("indirect", "b=@; V(y): V(y)==b;"),
            ("zero", "b=@; V(y)<+b; I(y)<+0;"),
            ("zero2", "b=@; I(y)<+ -0.001*b; V(y)<+0;"),
            ("loop", "b=@; for (i=0;i<(V(a)>1);i=i+1) V(yy)<+b;"),
            ("array", "b=@;arr[0]=b;arr[1]=1; i=0;V(y)<+arr[i];"),
        ]:
            signal(
                emit,
                "complex",
                tag + "-" + case,
                body.replace("@", expr),
                0 if case.startswith("zero") else expected,
                decl="real b,c,d,e; real arr[0:1]; electrical z; integer i; branch(y) yy;".replace(
                    "electrical z;", "electrical z;" if case == "through_probe" else ""
                ),
            )

    for name, expression, gain in [
        ("bare", "@", 1),
        ("product", "(1+@)*V(a)", 2),
        ("square", "(1+@)*(1+@)", 2),
        ("pow", "pow(2+@,2)", 4),
        ("sin", "sin(1+@)", math.cos(1)),
        ("exp", "exp(1+@)", math.e),
        ("table", '$table_model(1+@,"0 0;2 8")', 4),
        ("div", "2/(1+@)", -2),
        ("ddt", "ddt(@)", lambda s: s),
        ("delay", "absdelay(@,0.125)", lambda s: cmath.exp(-0.125 * s)),
        ("lp", "laplace_nd(@,{1},{1,0.25})", lambda s: 1 / (1 + 0.25 * s)),
        ("delayddt", "ddt(absdelay(@,0.125))", lambda s: s * cmath.exp(-0.125 * s)),
        ("lpddt", "laplace_nd(ddt(@),{1},{1,0.25})", lambda s: s / (1 + 0.25 * s)),
        ("select", "(V(a)>0 ? @ : 0)", 1),
        ("cancel", "@-@", 0),
        ("add", "@+@", 2),
    ]:
        for variant in ["inline", "temp"]:
            noise = 'white_noise(1,"thermal")'
            arg = noise if variant == "inline" else "b"
            pre = "" if variant == "inline" else "b=" + noise + ";"
            body = pre + "V(y)<+V(a)+(" + expression.replace("@", arg) + ");"
            if variant == "inline" and name in ("square", "add", "cancel"):
                gain1 = math.sqrt(2)
            else:
                gain1 = gain
            signal(
                emit,
                "noise",
                name + "-" + variant,
                body,
                gain1,
                "real b,c,d,e; integer i; branch(y) yy;",
            )


def prior(emit):
    def check(name, source, pins, circuit, analysis, want, col="V(P)", points=()):
        kind = analysis.split()[0].lstrip(".")
        if kind == "ac":
            want = [item for real in want for item in (real, 0)]
            col = col.removeprefix("Re(").removesuffix(")")
        emit(
            "prior",
            "cli",
            name,
            "H0",
            "replay.py sample order",
            want,
            source=source,
            kind=kind,
            nodes=pins,
            setup=circuit,
            analysis=analysis,
            signal=col,
            times=list(points),
        )

    pullup = "V1 v 0 DC 5 AC 1\nR1 v p 1k"
    gate = "Vg g 0 DC 0 PWL(0 0 1n 0 2n 1 3n 1 4n 0 6n 0)\n" + pullup
    ac = ".ac lin 2 1 10"
    tran = ".tran 0.1n 6n 0 0.1n"
    real_col = "Re(V(P))"
    for variant, otherwise in [("implicit", ""), ("explicit", "else I(sw)<+0;")]:
        relay = f"""module dut(p,n,g);
     inout p,n,g; electrical p,n,g; branch(p,n) sw;
     analog begin
       @(cross(V(g,n)-0.5,0));
       if (V(g,n)>0.5) V(sw)<+0; {otherwise}
     end
    endmodule"""
        check("relay_dc_" + variant, relay, "p 0 g", gate, ".dc Vg 0 1 1", [5, 0])
        check("relay_ac_" + variant, relay, "p 0 g", gate, ac, [1, 1], real_col)
        check("relay_tran_" + variant, relay, "p 0 g", gate, tran, [5, 0, 5], points=[0.6, 2.5, 4.5])
        mixed = f"""`timescale 1ns/1ps
    module dut(p);
     inout p; electrical p; branch(p) sw; reg k=0;
     initial begin #2 k=1; #2 k=0; end
     analog begin if(k) V(sw)<+0; {otherwise} end
    endmodule"""
        check("relay_ams_" + variant, mixed, "p", pullup, tran, [5, 0, 5], points=[1, 3, 5])

    for variant, bound in [("literal", "0"), ("parameter", "n")]:
        src = f"""module dut(p);
     inout p; electrical p; integer i; parameter integer n=0;
     analog for(i=0;i<{bound};i=i+1) V(p)<+0;
    endmodule"""
        check("zero_trip_" + variant, src, "p", pullup, ac, [1, 1], real_col)

    feed = "I1 0 p DC 1 AC 1"
    for variant, prefix in [
        ("plain", ""),
        ("literal", "for(i=0;i<1;i=i+1)"),
        ("parameter", "for(i=0;i<n;i=i+1)"),
    ]:
        src = f"""module dut(p);
     inout p; electrical p; branch(p) a,b;
     integer i; parameter integer n=1;
     analog begin {prefix} begin
       V(a)<+2*I(a); V(b)<+3*I(b);
     end end
    endmodule"""
        check("parallel_dc_" + variant, src, "p", feed, ".dc I1 1 2 1", [1.2, 2.4])
        check("parallel_ac_" + variant, src, "p", feed, ac, [1.2, 1.2], real_col)
        check(
            "same_branch_" + variant,
            src.replace("V(b)<+3*I(b)", "V(a)<+3*I(a)"),
            "p",
            feed,
            ".dc I1 1 2 1",
            [5, 10],
        )
        observed = f"""module dut(p,y);
     inout p,y; electrical p,y; branch(p) a,b;
     integer i; parameter integer n=1;
     analog begin {prefix} begin
        I(a)<+1e-3; I(b)<+2e-3;
     end V(y)<+1000*I(a); end
    endmodule"""
        check(
            "probe_" + variant,
            observed,
            "p y",
            feed + "\nRp p 0 1\nRy y 0 1k",
            ".dc I1 1 2 1",
            [1, 1],
            "V(Y)",
        )

    for func in ["asinh", "acosh"]:
        for scale in [10.0, 1e200]:
            src = f"""module dut(a,p); inout a,p; electrical a,p;
     analog V(p)<+{func}(V(a)*{scale}); endmodule"""
            sign = 1 if func == "asinh" else -1
            gain = 1 / math.sqrt(1.25**2 + sign * (1 / scale) ** 2)
            check(
                f"{func}_{scale:g}",
                src,
                "a p",
                "Va a 0 DC 1.25 AC 1\nRp p 0 1k",
                ac,
                [gain, gain],
                real_col,
            )

    for variant, arg, pre in [("inline", '2+ac_stim("ac")', ""), ("temp", "t", 't=2+ac_stim("ac");')]:
        src = f"""module dut(p);inout p;electrical p;real t;
     analog begin {pre} V(p)<+$table_model({arg},"0 0;3 6");end endmodule"""
        check("stim_table_" + variant, src, "p", "Rp p 0 1k", ac, [2, 2], real_col)

    for variant, event in [("bit", "clk[0]"), ("alias", "low")]:
        src = f"""`timescale 1ns/1ps
    module dut(p);inout p; electrical p;reg [1:0] clk=0;wire low;
     real s=0; assign low=clk[0];always #1 clk=clk+1;
     analog begin @(posedge {event}) s=s+1; V(p)<+s; end
    endmodule"""
        check(
            "clock_" + variant,
            src,
            "p",
            "Rp p 0 1k",
            tran,
            [0, 1, 1, 2, 2, 3],
            points=[0.5, 1.5, 2.5, 3.5, 4.5, 5.5],
        )

    def matrix(name, body, gate, want, pullup):
        src = f"module dut(p,g); inout p,g; electrical p,g; branch(p) a,b; integer i; parameter integer n=1; analog begin {body} end endmodule"
        for route in ("vm", "native"):
            emit(
                "prior",
                route,
                f"{name}/gate={gate}",
                "H0",
                "matrix solution V",
                [want],
                kind="matrix",
                source=src,
                bias=gate,
                pullup=pullup,
            )

    for g in (0, 1):
        for name, body in [
            ("relay", "if(V(g)>0.5)V(p)<+0;"),
            ("explicit", "if(V(g)>0.5)V(p)<+0;else I(p)<+0;"),
            ("runtime", "for(i=0;i<V(g);i=i+1)V(p)<+0;"),
        ]:
            matrix(name, body, g, 5 * (1 - g), True)
    for name, prefix in [
        ("direct", ""),
        ("one", "for(i=0;i<1;i=i+1)"),
        ("parameter", "for(i=0;i<n;i=i+1)"),
    ]:
        matrix(name, f"{prefix} begin V(a)<+2*I(a); V(b)<+3*I(b); end", 0, 1 / (1 / 2 + 1 / 3), False)
