"""Operating-point, transient, compiler and device observations from the follow-up audit."""

import math

AC = ".ac lin 2 1 10"
NOISE = ".noise V(y) Va lin 2 1 10"
CAPACITOR = -1e6 * math.expm1(-1e-8) * math.exp(-3.99e-6)


def main_cases(emit):
    def check(name, body, want, decl="", mode="op", *, circuit="Va a 0 DC 0 AC 1\nR1 y 0 1k"):
        source = (
            "`timescale 1ns/1ps\nmodule dut(a,y);\ninout a,y; electrical a,y;\n"
            f"{decl}\nanalog begin\n  {body}\nend\nendmodule\n"
        )
        analysis = {"op": ".op", "tran": ".tran 0.5n 6n 0 0.5n", "ac": AC, "noise": NOISE}[mode]
        measure = {
            "op": "V(y) DC",
            "tran": "V(y) at 2,6 ns",
            "ac": "V(y) Re Im at 1,10 Hz",
            "noise": "onoise at 1,10 Hz",
        }[mode]
        expected = {"ac": [want, 0, want, 0], "op": [want], "noise": [want, want], "tran": [0, want]}[
            mode
        ]
        emit(
            "main",
            "cli",
            name,
            task,
            measure,
            expected,
            source=source,
            kind=mode,
            nodes="a y",
            setup=circuit,
            analysis=analysis,
            signal="V(Y)",
            times=[2, 6] if mode == "tran" else [],
        )

    task = "E1"
    pulse = "reg k=0; real s=0;\ninitial begin #2 k=1; #0.010 k=0; end"
    for label, stmt in [
        ("event", "@(k) s=k;"),
        ("direct", "s=k;"),
        ("timer", "@(timer(2n)) s=1; @(timer(2.01n)) s=0;"),
    ]:
        check(label + "_integrator", stmt + " V(y)<+idt(s*1e9,0.0);", 0.01, pulse, "tran")
        target = CAPACITOR
        check(
            label + "_capacitor",
            stmt + " I(y)<+ -s*1e-3;",
            target,
            pulse,
            "tran",
            circuit="Va a 0 DC 0\nR1 y 0 1G\nC1 y 0 1p",
        )
    task = "F1"
    for tag, count in [("parameter", "N"), ("variable", "j"), ("literal", "3")]:
        check(
            "repeat_" + tag,
            "i=0; j=3; repeat(" + count + ") i=i+1; V(y)<+i;",
            3,
            "integer i,j; parameter integer N=3;",
        )
    task = "F5"
    for tag, test in [("rtoi", "$rtoi(i*1.1)"), ("simple", "i")]:
        check("while_" + tag, "i=0; while(" + test + "<3 && i<5) i=i+1; V(y)<+i;", 3, "integer i;")
    task = "F2"
    for name in ["lexp", "bounded_exp"]:
        fn = f"""analog function real {name};
     input x; real x;
     begin
       if (x>80.0) {name}=5.540622384e34*(1.0+x-80.0)-1.0;
       else if (x< -80.0) {name}=1.804851387e-35-1.0;
       else {name}=exp(x)-1.0;
     end
    endfunction"""
        check(name, "V(y)<+" + name + "(V(a));", 0, fn)
    task = "F3"
    bump = "integer i,j;\nanalog function integer bump; inout v; integer v; begin v=v+1; bump=v; end endfunction"
    for tag, stmt, want in [
        ("and", "j=0 && bump(i);", 0),
        ("or", "j=1 || bump(i);", 1),
        ("case", "case(1) 1:j=2; bump(i):j=3; endcase", 2),
        ("ternary", "j=1 ? 1 : bump(i);", 1),
    ]:
        task = "F4" if tag == "case" else "F3"
        check("lazy_" + tag, "i=0; " + stmt + " V(y)<+10*i+j;", want, bump)
    task = "F3"
    check("guard_div", "i=0; j=i!=0 && 7/i>1; V(y)<+j;", 0, "integer i,j;")
    task = "F6"
    check("real_width", "x=2.5; b=x+(8'd255+8'd2); V(y)<+b;", 3.5, "real x,b;")
    check("param_width", "V(y)<+b;", 3.5, "parameter real x=2.5; parameter real b=x+(8'd255+8'd2);")
    for tag, expr, want in [
        ("param_pow", "pow(abs(V(a)),p)", 0),
        ("literal_pow", "pow(abs(V(a)),1.001)", 0),
        ("flat_sqrt", "sqrt(max(V(a)-1.0,0.0))", 0),
        ("guard_sqrt", "(V(a)>1.0?sqrt(V(a)-1.0):0.0)", 0),
        ("tanh", "tanh(20.0+1e16*V(a))-1.0", 1e16 / math.cosh(20) ** 2),
        ("tanh_control", "-2.0/(exp(2.0*(20.0+1e16*V(a)))+1.0)", 1e16 / math.cosh(20) ** 2),
    ]:
        task = "D4" if tag.startswith("tanh") else "D1" if tag.endswith("pow") else "D2"
        check(tag, "V(y)<+" + expr + ";", want, "parameter real p=1.001;", "ac")
    task = "S1"
    for tag, label in [("plain", "thermal"), ("collision", "$rspice$ac_stim$re$abc")]:
        stmt = 'V(y)<+V(a)+white_noise(1,"' + label + '");'
        for mode in ("ac", "noise"):
            check("label_" + tag + "_" + mode, stmt, 1, mode=mode)
    task = "S2"
    for tag, expr, expected in [
        ("table", '$table_model(1+@,"0 0;2 8")', 4),
        ("denominator", "2/(1+@)", 2),
    ]:
        for variant in ["inline", "temp"]:
            n = 'white_noise(1,"thermal")'
            pre = "" if variant == "inline" else "b=" + n + "; "
            check(
                tag + "_" + variant,
                pre + "V(y)<+V(a)+" + expr.replace("@", n if not pre else "b") + ";",
                expected,
                "real b;",
                "noise",
            )
    task = "F7"
    for label, literal in [("one", "'1"), ("x", "'x"), ("z", "'z")]:
        bits = "4'b" + literal[-1] * 4
        for variant, operand in [("fill", literal), ("sized", bits), ("digital", "ref_bit")]:
            declaration = f"reg [3:0] data={bits};" + (
                f" wire ref_bit=(data==={literal});" if variant == "digital" else ""
            )
            expr = operand if variant == "digital" else f"(data==={operand})"
            check("match_" + label + "_" + variant, "V(y)<+" + expr + ";", 1, declaration)


def frontend(emit):
    def case(name, want, body, more="", arg=0.0, slope=0.0):
        src = f"""module dut(u,p);
     inout u,p; electrical u,p;
     integer i,j,k; real x,y;
     {more}
     analog begin
      {body}
     end
    endmodule
    """
        emit(
            "frontend",
            "cli",
            name,
            task,
            "I",
            [want],
            source=src,
            kind="op",
            nodes="u p",
            setup=f"Vu u 0 DC {arg}\nR1 p 0 1",
            analysis=".op",
            signal="V(P)",
            invert=True,
        )
        for route in ("vm", "native"):
            emit(
                "frontend",
                route,
                name,
                task,
                "I,dI_dV",
                [want, slope],
                source=src,
                bias=arg,
                kind="slope",
            )

    task = "F1"
    for tag, repeat_count, setup, declaration in [
        ("literal", "3", "", ""),
        ("parameter", "N", "", "parameter integer N=3;"),
        ("variable", "j", "j=3;", ""),
        ("localparam", "N", "", "localparam integer N=3;"),
    ]:
        for kind, loop in [
            ("repeat", f"repeat({repeat_count})"),
            ("for", f"for(k=0;k<{repeat_count};k=k+1)"),
        ]:
            case(f"{kind}_{tag}", 3, f"x=0; {setup} {loop} x=x+V(u); I(p)<+x;", declaration, 1, 3)
    case("repeat_snapshot", 3, "i=0; j=3; repeat(j) begin i=i+1; j=0; end I(p)<+i;")
    case("repeat_zero", 0, "i=0; j=0; repeat(j) i=i+1; I(p)<+i;")
    case("repeat_gain", 3, "i=0; repeat(N) i=i+1; I(p)<+i*V(u);", "parameter integer N=3;", 1, 3)
    case("repeat_gain_real", 3, "x=0; repeat(N) x=x+1.0; I(p)<+x*V(u);", "parameter integer N=3;", 1, 3)
    case("direct_contribution", 3, "I(p)<+3*V(u);", "", 1, 3)
    case("repeat_parameter_integer", 3, "i=0; repeat(N) i=i+1; I(p)<+i;", "parameter integer N=3;")
    case("repeat_parameter_real", 3, "x=0; repeat(N) x=x+1.0; I(p)<+x;", "parameter integer N=3;")
    case("repeat_variable_integer", 3, "i=0; j=3; repeat(j) i=i+1; I(p)<+i;")
    case("repeat_variable_real", 3, "x=0; j=3; repeat(j) x=x+1.0; I(p)<+x;")
    task = "F2"
    for fname in ["lexp", "bounded_exp"]:
        for variant, scale, offset, threshold in [
            ("canonical", "1.0", "0.0", 80),
            ("diode", "1.0", "1.0", 80),
            ("half", "0.5", "0.0", 160),
        ]:
            function = f"""analog function real {fname};
     input v; real v;
     begin
      if (v>{threshold}.0) {fname}=5.540622384e34*(1.0+{scale}*v-80.0)-{offset};
      else if (v< -{threshold}.0) {fname}=1.804851387e-35-{offset};
      else {fname}=exp({scale}*v)-{offset};
     end
     endfunction"""
            for arg in (0.0, 1.0):
                exp = math.exp(float(scale) * arg)
                case(
                    f"{fname}_{variant}_{arg}",
                    exp - float(offset),
                    f"I(p)<+{fname}(V(u));",
                    function,
                    arg,
                    float(scale) * exp,
                )
    task = "F3"
    bump = """analog function integer bump;
 inout v; integer v;
 begin v=v+1; bump=v; end
 endfunction"""
    for name, op, expect in [("and", "i!=0 &&", 0), ("or", "i==0 ||", 1), ("ternary", "i==0 ? 1 :", 1)]:
        case(name + "_intdiv", expect, f"i=0; k={op} (7/i>1); I(p)<+k;")
        case(
            name + "_array", expect, f"i=0; a[0]=2; a[1]=1; k={op} (a[2+i]>1); I(p)<+k;", "real a[0:1];"
        )
        case(name + "_bump", expect, f"i=0; j=0; k={op} bump(j); I(p)<+10*j+k;", bump)
        case(name + "_bump_taken", 11, f"i=1; j=0; k={op} bump(j); I(p)<+10*j+k;", bump)
    task = "F4"
    case("case_late", 2, "i=0; j=0; case(1) 1: j=2; bump(i): j=3; endcase I(p)<+10*i+j;", bump)
    case("case_first", 13, "i=0; j=0; case(1) bump(i): j=3; 1: j=2; endcase I(p)<+10*i+j;", bump)
    task = "F5"
    for exprname, expr in [("plain", "i"), ("rtoi", "$rtoi(i*1.1)"), ("clog2", "$clog2(i+2)")]:
        case("while_" + exprname, 3, f"i=0; while ({expr}<3 && i<5) i=i+1; I(p)<+i;")
        case("for_" + exprname, 3, f"for (i=0; {expr}<3 && i<5; i=i+1) j=i; I(p)<+i;")
    func = """analog function integer countto;
 input v; integer v, t;
 begin t=0; while(t<v) t=t+1; countto=t; end
 endfunction"""
    case("while_pure_function", 3, "i=0; while(countto(i)<3 && i<5) i=i+1; I(p)<+i;", func)
    case(
        "while_pure_control",
        3,
        "i=0; j=0; while(j<3 && i<5) begin i=i+1; j=countto(i); end I(p)<+i;",
        func,
    )
    task = "F6"
    for operand, tag, expected in [("(8'd255+8'd2)", "addition", 1), ("-(8'sh80)", "negation", -128)]:
        case(
            "real_par_" + tag,
            2.5 + expected,
            "I(p)<+result;",
            f"parameter real base=2.5; parameter real result=base+{operand};",
        )
        case("real_analog_" + tag, 2.5 + expected, f"x=2.5; y=x+{operand}; I(p)<+y;")
        case(
            "real_arg_" + tag,
            2.5 + expected,
            f"I(p)<+fun({operand});",
            "analog function real fun; input v; real v; fun=2.5+v; endfunction",
        )


def pulse(emit):
    base = """`timescale 1ns/1ps
module dut(p);
  inout p;
  electrical p;
  reg k=0;
  real s=0;
  initial begin #2 k=1; #0.010 k=0; end
  {digital}
  analog begin
    {assign}
    {contribution}
  end
endmodule
"""
    cases = {
        "change": ("", "@(k) s=k;"),
        "edges": ("", "@(posedge k) s=1; @(negedge k) s=0;"),
        "computed": ("", "@(k==1) s=k;"),
        "direct": ("", "s=k;"),
        "digital": ("always @(k) s=k;", ""),
        "timer": ("", "@(timer(2n)) s=1; @(timer(2.01n)) s=0;"),
    }
    models = {
        "idt": ("V(p)<+idt(s*1e9,0.0);", "R1 p 0 1k"),
        "capacitor": ("I(p)<+-s*1e-3;", "R1 p 0 1G\nC1 p 0 1p"),
    }

    for model, (contribution, load) in models.items():
        target = CAPACITOR if model == "capacitor" else 0.01
        for control, (digital, assignment) in cases.items():
            source = base.format(digital=digital, assign=assignment, contribution=contribution)
            for step in ["0.5n", "0.1n", "0.037n"]:
                emit(
                    "pulse",
                    "cli",
                    f"{model}/{control}/{step}",
                    "E1",
                    "V(p) at 2,6 ns",
                    [0, target],
                    source=source,
                    kind="tran",
                    nodes="p",
                    setup=load,
                    analysis=f".tran {step} 6n 0 {step}",
                    signal="V(P)",
                    times=[2, 6],
                )


def coupled(emit):
    def run(name, task, decl, body, kind, value):
        source = f"`timescale 1ns/1ps\nmodule dut(a,p); inout a,p; electrical a,p; {decl}\nanalog begin {body} end\nendmodule\n"
        if kind == "ac":
            measure, expected = "V(p) real at 1,10 Hz with Im=0", [value, 0, value, 0]
        elif kind == "op":
            measure, expected = "V(p) DC", [value]
        else:
            measure = "V(p) at 2 ns" if kind.endswith("rise") else "V(p) at 6 ns"
            expected = [value]
        for route in ("vm", "native"):
            emit("coupled", route, name, task, measure, expected, source=source, kind=kind)

    pulse = "reg k=0; real s=0; initial begin #2 k=1; #0.010 k=0; end"
    for tag, control in [
        ("event", "@(k) s=k;"),
        ("direct", "s=k;"),
        ("edges", "@(posedge k) s=1; @(negedge k) s=0;"),
        ("timer", "@(timer(2n)) s=1; @(timer(2.01n)) s=0;"),
    ]:
        for kind, expr, end in [
            ("idt", "V(p)<+idt(1e9*s,0.0);", 0.01),
            ("cap", "I(p)<+ -1e-3*s;", CAPACITOR),
        ]:
            for when, expected in [("rise", 0.0), ("end", end)]:
                run(
                    f"{tag}_{kind}_{when}", "E1", pulse, f"{control} {expr}", f"{kind}_{when}", expected
                )
    for name, task, decl, body, want in [
        ("literal", "F1", "integer i;", "i=0; repeat(3) i=i+1; V(p)<+i;", 3.0),
        ("parameter", "F1", "integer i; parameter integer N=3;", "i=0; repeat(N) i=i+1; V(p)<+i;", 3.0),
        ("variable", "F1", "integer i,j;", "i=0; j=3; repeat(j) i=i+1; V(p)<+i;", 3.0),
        ("while_plain", "F5", "integer i;", "i=0; while(i<3 && i<5) i=i+1; V(p)<+i;", 3.0),
        ("while_rtoi", "F5", "integer i;", "i=0; while($rtoi(i*1.1)<3 && i<5) i=i+1; V(p)<+i;", 3.0),
        (
            "short_circuit",
            "F3",
            "integer i,k; analog function integer bump; inout v; integer v; begin v=v+1; bump=v; end endfunction",
            "i=0; k=0 && bump(i); V(p)<+10*i+k;",
            0.0,
        ),
        ("guarded_divide", "F3", "integer i,k;", "i=0; k=(i!=0 && 7/i>1); V(p)<+k;", 0.0),
        ("match_one_fill", "F7", "reg [3:0] data=4'b1111;", "V(p)<+(data==='1);", 1.0),
        ("match_one_sized", "F7", "reg [3:0] data=4'b1111;", "V(p)<+(data===4'b1111);", 1.0),
        ("match_x_fill", "F7", "reg [3:0] data=4'bxxxx;", "V(p)<+(data==='x);", 1.0),
        ("match_z_fill", "F7", "reg [3:0] data=4'bzzzz;", "V(p)<+(data==='z);", 1.0),
        ("constant_sqrt", "D3", "parameter real q=1.001;", "V(p)<+V(a)+sqrt(max(q-2.0,0.0));", 0.0),
        ("unused_sqrt", "D3", "real t;", "t=V(a); t=0.0; V(p)<+sqrt(t);", 0.0),
        ("packed_add", "F6", "real x,b;", "x=2.5; b=x+(8'd255+8'd2); V(p)<+b;", 3.5),
        (
            "packed_control",
            "F6",
            "parameter real x=2.5; parameter real b=x+(8'd255+8'd2);",
            "V(p)<+b;",
            3.5,
        ),
        ("clamp_sqrt", "D2", "", "V(p)<+sqrt(max(V(a)-1.25,0.0));", 0.0),
        ("guarded_sqrt", "D2", "", "V(p)<+(V(a)>1.25?sqrt(V(a)-1.25):0.0);", 0.0),
    ]:
        run(name, task, decl, body, "op", want)
    for func in ["lexp", "bounded_exp"]:
        decl = f"analog function real {func}; input x; real x; begin if(x>80.0) {func}=5.540622384e34*(1.0+x-80.0)-1.0; else if(x< -80.0) {func}=1.804851387e-35-1.0; else {func}=exp(x)-1.0; end endfunction"
        run(func, "F2", decl, f"V(p)<+{func}(V(a));", "op", 0.0)
    for name, task, body, want in [
        ("tanh_shift", "D4", "V(p)<+tanh(20.0+1e16*V(a))-1.0;", 1e16 / math.cosh(20) ** 2),
        (
            "tanh_control",
            "D4",
            "V(p)<+ -2.0/(exp(2.0*(20.0+1e16*V(a)))+1.0);",
            1e16 / math.cosh(20) ** 2,
        ),
        ("pow_literal", "D1", "V(p)<+pow(abs(V(a)),1.001);", 0.0),
        ("pow_param", "D1", "V(p)<+pow(abs(V(a)),ex);", 0.0),
        ("noise_normal", "S1", 'V(p)<+V(a)+white_noise(1.0,"thermal");', 1.0),
        ("noise_prefix", "S1", 'V(p)<+V(a)+white_noise(1.0,"$rspice$ac_stim$re$abc");', 1.0),
    ]:
        run(name, task, "parameter real ex=1.001;", body, "ac", want)


def wasm(emit):
    for name, task, decl, body, bias, parameter, value, slope in [
        (
            "repeat",
            "F1",
            "parameter integer N=3; integer i;",
            "i=0;repeat(N) i=i+1; I(y)<+i*V(a);",
            1.0,
            3.0,
            3.0,
            3.0,
        ),
        ("literal", "F1", "integer i;", "i=0;repeat(3) i=i+1; I(y)<+i*V(a);", 1.0, 3.0, 3.0, 3.0),
        (
            "while_rtoi",
            "F5",
            "integer i;",
            "i=0;while($rtoi(i*1.1)<3 && i<5) i=i+1; I(y)<+i*V(a);",
            1.0,
            3.0,
            3.0,
            3.0,
        ),
        (
            "while_plain",
            "F5",
            "integer i;",
            "i=0;while(i<3 && i<5) i=i+1; I(y)<+i*V(a);",
            1.0,
            3.0,
            3.0,
            3.0,
        ),
        ("pow_p", "D1", "parameter real p=1.001;", "I(y)<+pow(abs(V(a)),p);", 0.0, 1.001, 0.0, 0.0),
        ("pow_lit", "D1", "", "I(y)<+pow(abs(V(a)),1.001);", 0.0, 1.001, 0.0, 0.0),
        ("tanh", "D4", "", "I(y)<+tanh(20.0+V(a)*1e16)-1.0;", 0.0, 0.0, 0.0, 1e16 / math.cosh(20) ** 2),
        (
            "tanh_control",
            "D4",
            "",
            "I(y)<+ -2.0/(exp(2.0*(20.0+V(a)*1e16))+1.0);",
            0.0,
            0.0,
            0.0,
            1e16 / math.cosh(20) ** 2,
        ),
        ("clamp", "D2", "", "I(y)<+sqrt(max(V(a)-1.0,0.0));", 0.0, 0.0, 0.0, 0.0),
        ("guard", "D2", "", "I(y)<+(V(a)>1.0?sqrt(V(a)-1.0):0.0);", 0.0, 0.0, 0.0, 0.0),
    ]:
        source = f"module dut(a,y); inout a,y; electrical a,y; {decl} analog begin {body} end endmodule"
        emit(
            "wasm",
            "wasmi",
            name,
            task,
            "status,value,Jacobian",
            [0, value, slope],
            kind="wasm",
            source=source,
            bias=bias,
            parameter=parameter,
        )
