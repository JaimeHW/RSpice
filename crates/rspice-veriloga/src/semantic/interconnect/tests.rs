//! Annex F.2.1 step 4a on ports that declare nothing: digital code's use makes
//! one discrete, an analog block's makes it continuous, and a structural
//! port takes the domain of the ports it joins.

use super::*;
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::source::SourceId;

fn parse(source: &str) -> SourceFile {
    let tokens = Lexer::new(source, SourceId::new(0))
        .collect_tokens()
        .unwrap_or_else(|error| panic!("lexes: {error}"));
    Parser::new(&tokens)
        .parse()
        .unwrap_or_else(|error| panic!("parses: {error}"))
}

fn implicit(source: &str) -> HashMap<SmolStr, HashSet<SmolStr>> {
    implicitly_discrete_ports(&parse(source), &DisciplineDb::with_standard())
}

fn ports(found: &HashMap<SmolStr, HashSet<SmolStr>>, module: &str) -> Vec<String> {
    let mut ports: Vec<String> = found
        .get(module)
        .into_iter()
        .flatten()
        .map(ToString::to_string)
        .collect();
    ports.sort();
    ports
}

/// An input that declares nothing, read by an analog block.
const AMP: &str = "module amp(a, y);\n\
                   \x20   input a; output y; electrical y;\n\
                   \x20   analog V(y) <+ 2.0 * V(a);\n\
                   endmodule\n";

/// An input that declares nothing, read by an `assign`.
const BUF: &str = "module buf1(y, a);\n\
                   \x20   input a; output y;\n\
                   \x20   assign y = a;\n\
                   endmodule\n";

/// ivtest's `defparam3.5`: `module_a`'s `in0` declares nothing and only
/// `always @(in0)` reads it, so it is digital, and so is `module_b`'s `in0`,
/// which only joins it. `main` drives `in0` from a `reg`, as Icarus runs it;
/// the analog `in0` it was refused for was step 4a unread.
#[test]
fn an_input_only_an_always_block_reads_is_discrete_through_its_structural_parent() {
    let found = implicit(
        "module module_a(out0, in0);\n\
         \x20   input in0; output [5:0] out0;\n\
         \x20   parameter [5:0] ident0 = 0; parameter [5:0] ident1 = 5'h11;\n\
         \x20   reg [5:0] out0;\n\
         \x20   always @(in0) if (in0) out0 = ident0; else out0 = ident1;\n\
         endmodule\n\
         module module_b(out0, out1, in0, in1);\n\
         \x20   input in0, in1; output [5:0] out0, out1;\n\
         \x20   module_a testmodA(.out0(out0), .in0(in0));\n\
         \x20   module_a testmodB(.out0(out1), .in0(in1));\n\
         endmodule\n\
         module main();\n\
         \x20   reg in0, in1; wire [5:0] out0, out1;\n\
         \x20   module_b NameB(.out0(out0), .out1(out1), .in0(in0), .in1(in1));\n\
         endmodule\n",
    );
    assert_eq!(ports(&found, "module_a"), ["in0"]);
    assert_eq!(ports(&found, "module_b"), ["in0", "in1", "out0", "out1"]);
}

/// A continuous assignment is digital behavioural code too: the input it
/// reads and the output it drives are both discrete, and so are the ports
/// of a structural parent that only join them.
#[test]
fn ports_an_assign_reads_and_drives_are_discrete() {
    let found = implicit(&format!(
        "{BUF}module wrap(y, a);\n\
         \x20   input a; output y;\n\
         \x20   buf1 u(y, a);\n\
         endmodule\n"
    ));
    assert_eq!(ports(&found, "buf1"), ["a", "y"]);
    assert_eq!(ports(&found, "wrap"), ["a", "y"]);

    // A task's own argument of the same name is not the port, which takes
    // the domain of the analog port it joins.
    let found = implicit(&format!(
        "{AMP}module shadow(a, y);\n\
         \x20   input a; output y;\n\
         \x20   integer r;\n\
         \x20   task t; input a; begin r = a; end endtask\n\
         \x20   amp an(a, y);\n\
         endmodule\n"
    ));
    assert_eq!(ports(&found, "shadow"), Vec::<String>::new());
}

/// An input only an analog block reads is a continuous node, and so is the
/// structural port that joins it.
#[test]
fn an_input_only_an_analog_block_reads_stays_analog() {
    let found = implicit(&format!(
        "{AMP}module wrap(a, y);\n\
         \x20   input a; output y;\n\
         \x20   amp u(a, y);\n\
         endmodule\n"
    ));
    assert_eq!(ports(&found, "amp"), Vec::<String>::new());
    assert_eq!(ports(&found, "wrap"), Vec::<String>::new());
    let file = parse(AMP);
    let Some(Item::Module(amp)) = file.items.first() else {
        panic!("one module");
    };
    assert!(analog_touches(amp, "a"));
    assert!(!digital_uses(amp, "a"));
}

/// A port both domains use stays analog. In one module, the analog block's
/// probe keeps it a node whatever its `always` block reads; across two
/// children, continuous wins over discrete (step 4b), so the digital child's
/// input is still where a connect module converts, and the structural
/// output that only joins the digital child's output is discrete.
#[test]
fn a_port_both_domains_read_stays_analog() {
    let found = implicit(
        "module both(a, y, q);\n\
         \x20   input a; output y, q; electrical y; reg q;\n\
         \x20   always @(a) q = a;\n\
         \x20   analog V(y) <+ V(a);\n\
         endmodule\n\
         module wrap(a, y, q);\n\
         \x20   input a; output y, q;\n\
         \x20   both u(a, y, q);\n\
         endmodule\n",
    );
    assert_eq!(ports(&found, "both"), Vec::<String>::new());
    assert_eq!(ports(&found, "wrap"), ["q"]);

    let found = implicit(&format!(
        "{BUF}{AMP}module tee(a, y, q);\n\
         \x20   input a; output y, q;\n\
         \x20   buf1 d(q, a);\n\
         \x20   amp an(a, y);\n\
         endmodule\n"
    ));
    assert_eq!(ports(&found, "tee"), ["q"]);
}

/// A port of a digital module that nothing reads and that joins nothing is
/// the wire section 12.3.3 declares it, which a structural parent joins as a
/// discrete port. In a module with no content of either domain it stays
/// undetermined, and so does one that joins a cell the source does not
/// define.
#[test]
fn an_unused_port_is_discrete_only_where_its_module_is_digital() {
    let found = implicit(
        "module idle(clk, y, x);\n\
         \x20   input clk, x; output y; reg y;\n\
         \x20   initial y = 0;\n\
         \x20   spice_cell c1(x);\n\
         endmodule\n\
         module wrap(clk, y);\n\
         \x20   input clk; output y;\n\
         \x20   idle u(clk, y);\n\
         endmodule\n\
         module stub(a);\n\
         \x20   input a;\n\
         endmodule\n",
    );
    assert_eq!(ports(&found, "idle"), ["clk"]);
    assert_eq!(ports(&found, "wrap"), ["clk", "y"]);
    assert_eq!(ports(&found, "stub"), Vec::<String>::new());
}

/// A port of a module with an analog block and digital content that neither
/// block uses takes the domain of the ports it joins below (Annex F.2.1 step
/// 4b): discrete where they all are, continuous where one is, and an analog
/// node where one is a cell the source does not define. One that joins
/// nothing is the wire the module's digital content makes it.
#[test]
fn a_mixed_modules_unused_port_takes_the_domain_of_the_ports_it_joins() {
    let found = implicit(&format!(
        "{BUF}{AMP}module mixed(c, d, a, s, u, y, q, z);\n\
         \x20   input c, d, a, s, u; output y, q, z; electrical y;\n\
         \x20   reg r;\n\
         \x20   always @(c) r = c;\n\
         \x20   buf1 b1(q, d);\n\
         \x20   amp a1(a, z);\n\
         \x20   spice_cell x1(s);\n\
         \x20   analog V(y) <+ 1.0;\n\
         endmodule\n"
    ));
    assert_eq!(ports(&found, "mixed"), ["c", "d", "q", "u"]);
}

#[test]
fn input_only_leaf_ports_follow_unambiguous_digital_parents() {
    let source = "module leaf(data); input [3:0] data; endmodule
                  module top; reg [3:0] data; leaf u(data); endmodule";
    assert_eq!(ports(&implicit(source), "leaf"), ["data"]);
    let mixed = format!(
        "{source} module analog_parent(p); inout p; electrical p;
                         leaf u(p); analog I(p)<+1; endmodule"
    );
    assert!(ports(&implicit(&mixed), "leaf").is_empty());
}
