//! IEEE 1800-2017 sections 6.8 and 6.11.2. A two-state destination
//! publishes only changes surviving its own assignment conversion.

use super::*;

/// IEEE 1800-2017 §§4.4, 10.4.2. Triggering the event does not advance
/// the current process through the NBA region. Icarus 13 makes these
/// writes visible immediately in the pv_wr_vec2[_a]_nb_ec cases.
#[test]
fn event_controlled_vector_and_array_updates_wait_for_the_nba_region() {
    let result = both_sv_orders(
        r#"module tb;
  bit [3:0] x; bit [3:0] a[1:0];
  event e;
  initial begin
    x = 0; a[0] = 0; a[1] = 0;
    x[2:1] <= @e 2'b10;
    a[0][2:1] <= @e 2'b10;
    -> e;
    $display("%0t %b %b", $time,x,a[0]);
    #0 $display("%0t %b %b", $time,x,a[0]);
    $strobe("%0t %b %b", $time,x,a[0]);
    #1 $display("%0t %b %b", $time,x,a[0]);
  end
endmodule"#,
    );
    assert_eq!(
        result,
        "0 0000 0000\n0 0000 0000\n0 0100 0100\n1 0100 0100\n"
    );
}

fn run(source: &str, schedule: HdlSchedule) -> String {
    stdout(&testbench(
        &[("typed.sv", source)],
        &HdlTestbenchOptions {
            schedule,
            ..Default::default()
        },
    ))
}

fn check_edges(mirror: Option<&str>) {
    let observe = r#"
        always @(dst) $display("dst %0d %b", $time, dst);
        always @(posedge dst) $display("dst rise %0d", $time);
        always @(negedge dst) $display("dst fall %0d", $time);
        initial begin
            #1;
            repeat (4) begin #2; $display("sample %0d %b", $time, dst); end
        end
    "#;
    let (child, connection) = match mirror {
        Some(op) => (
            String::new(),
            format!("bit dst; always @(src) dst {op} src; {observe}"),
        ),
        None => (
            format!("module sink(input var bit dst); {observe} endmodule"),
            "sink u(.dst(src));".into(),
        ),
    };
    let source = format!(
        r#"`timescale 1ns/1ns
        {child}
        module top;
            logic src = 0;
            {connection}
            always @(src) $display("src %0d %b", $time, src);
            always @(posedge src) $display("src rise %0d", $time);
            always @(negedge src) $display("src fall %0d", $time);
            initial begin #2 src=1'bx; #2 src=1; #2 src=1'bz; #2 src=0; end
        endmodule"#
    );
    // The independent listeners at the same tick can run in either order.
    let mut expected = [
        "src 2 x",
        "src 4 1",
        "src 6 z",
        "src 8 0",
        "src rise 2",
        "src rise 4",
        "src fall 6",
        "src fall 8",
        "dst 4 1",
        "dst 6 0",
        "dst rise 4",
        "dst fall 6",
        "sample 3 0",
        "sample 5 1",
        "sample 7 0",
        "sample 9 0",
    ];
    expected.sort_unstable();
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let text = run(&source, schedule);
        let mut actual: Vec<_> = text.lines().collect();
        actual.sort_unstable();
        assert_eq!(actual, expected, "{source}");
    }
}

#[test]
fn two_state_blocking_and_nba_edges_use_the_converted_value() {
    check_edges(Some("="));
    check_edges(Some("<="));
}

#[test]
fn two_state_variable_port_observes_only_converted_changes() {
    check_edges(None);
}

#[test]
fn two_state_overrides_and_memory_loads_preserve_four_state_sources() {
    let source = r#"module top;
        bit [3:0] mem [0:1];
        logic [3:0] src;
        bit [3:0] dst;
        integer fd, bad;
        initial begin
            bad=2;
            $display("%b %b %b", dst, mem[0], mem[bad]);
            fd = $fopen("data.mem", "w");
            $fdisplay(fd, "10xz z11z");
            $fclose(fd);
            $readmemb("data.mem", mem);
            src=4'b01zx;
            force dst=src;
            #1 $display("%b %b %b %b", src, dst, mem[0], mem[1]);
            src=4'bx01z;
            #1 $display("%b %b", src, dst);
            release dst;
            #1 $display("%b", dst);
        end
    endmodule"#;
    assert_eq!(
        run(source, HdlSchedule::Source),
        "0000 0000 0000\n01zx 0100 1000 0110\nx01z 0010\n0010\n"
    );
}

#[test]
fn two_state_invalid_bit_and_memory_indices_differ_from_invalid_part_selects() {
    // IEEE 1800-2017 11.5.1 and Table 7-1. The bit-select rule does not
    // apply to an indexed part-select, even one exactly one bit wide.
    let source = r#"module top;
        bit [3:0] bits;
        logic [3:0] four;
        bit [3:0] mem [0:1];
        integer bad;
        initial begin
            bits=4'b1010; four=bits; mem[0]=bits;
            bad=4;
            $display("%b %b %b %b %b %b", bits[bad], bits[bad +: 1],
                bits[bad -: 3], four[bad], mem[bad], mem[0][bad]);
            bad=4'bxxxx;
            $display("%b %b %b %b %b %b", bits[bad], bits[bad +: 1],
                bits[bad -: 3], four[bad], mem[bad], mem[0][bad]);
        end
    endmodule"#;
    assert_eq!(
        run(source, HdlSchedule::Source),
        "0 x x10 x 0000 0\n0 x xxx x 0000 0\n"
    );
}

#[test]
fn two_state_selected_writes_resize_before_clearing_unknowns() {
    let source = r#"module top;
        bit [0:7] dst;
        bit [7:0] mem [0:1];
        logic signed [3:0] src;
        byte a;
        shortint b;
        int c;
        longint d;
        integer offset;
        initial begin
            src=4'sbx1z1;
            a=src; b=src; c=src; d=src;
            $display("%b %0d %0d %0d %0d", src, a, b, c, d);
            dst=8'hff; mem[1]=8'hff; offset=2;
            src=4'b1x0z;
            dst[offset +: 4] <= src;
            mem[1][offset +: 4] = src;
            offset=0;
            src=4'b1111;
            #1 $display("%b %b", dst, mem[1]);
        end
    endmodule"#;
    assert_eq!(
        run(source, HdlSchedule::Source),
        "x1z1 5 5 5 5\n11100011 11100011\n"
    );
}

#[test]
fn array_patterns_observe_resolved_words_before_two_state_conversion() {
    let src = r#"module top;
    logic [3:0] src[1:0][0:1];
    wire [3:0] dst[0:1][9:8];
    bit [3:0] mirror[1:0];
    assign dst = src;
    assign dst[1][8] = 4'b1001;
    assign mirror = '{dst[0][9], dst[1][8]};
    initial begin
        src[1][0] = 4'b1xz0; src[1][1] = 2; src[0][0] = 3; src[0][1] = 'z;
        #1 $display("%b %b %b %b %b %b", dst[0][9], dst[0][8], dst[1][9], dst[1][8], mirror[1], mirror[0]);
        src[1][0] = 15; src[0][1] = 4'b1100;
        #1 $display("%b %b %b %b %b %b", dst[0][9], dst[0][8], dst[1][9], dst[1][8], mirror[1], mirror[0]);
    end
endmodule"#;
    for order in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        assert_eq!(
            run(src, order),
            "1xz0 0010 0011 1001 1000 1001\n1111 0010 0011 1x0x 1111 1000\n"
        );
    }
}
