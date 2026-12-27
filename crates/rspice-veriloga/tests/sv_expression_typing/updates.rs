use super::*;

#[test]
fn update_result_width_precedes_assignment_conversion_and_indices_run_once() {
    let source = "module m;
        logic signed [3:0] i;
        logic [7:0] pre, post, wrapped, bits;
        logic [1:0] shorted;
        logic [128:0] x, previous, next;
        logic [3:0] a[0:1];
        logic [1:0] index;
        logic [3:0] old, updated;
        initial begin
            i=7; pre=++i; post=i--; wrapped=i;
            shorted='0; shorted[0]=0 && (++i > 0);
            shorted[1]=1 || (--i > 0);
            bits=$bits(i++);
            x='1; previous=x++; next=--x;
            a[0]=9; a[1]=2; index=0;
            old=a[index++]++; updated=--a[index++];
        end endmodule";
    let [
        pre,
        post,
        wrapped,
        bits,
        shorted,
        i,
        previous,
        next,
        index,
        old,
        updated,
        a,
        b,
    ] = execute(
        source,
        [
            "pre", "post", "wrapped", "bits", "shorted", "i", "previous", "next", "index", "old",
            "updated", "a[0]", "a[1]",
        ],
    );
    assert_eq!([pre, post, wrapped], ["11111000", "11111000", "00000111"]);
    assert_eq!([bits, shorted, i], ["00000100", "10", "0111"]);
    assert_eq!([previous, next], ["1".repeat(129), "1".repeat(129)]);
    assert_eq!(
        [index, old, updated, a, b],
        ["10", "1001", "0001", "1010", "0001"]
    );
}

#[test]
fn update_expressions_preserve_local_state_and_skip_unchosen_arms() {
    let source = "module m;
        function automatic logic [11:0] f(input logic [3:0] value);
            logic [3:0] a,b;
            a=value++; b=--value;
            return {a,b,value};
        endfunction
        localparam [11:0] P=f(5);
        logic [11:0] p,q;
        logic [3:0] i,j,r,s;
        logic choose;
        initial begin
            p=P; q=f(9);
            i=3; j=5; choose=0;
            r=choose ? ++i : j--;
            s=choose ? j++ : --i;
        end endmodule";
    assert_eq!(
        execute(source, ["p", "q", "r", "s", "i", "j"]),
        [
            "010101010101",
            "100110011001",
            "0101",
            "0010",
            "0010",
            "0100"
        ]
    );
}

#[test]
fn update_expressions_require_writable_procedural_storage() {
    for body in [
        "wire w; initial q=w++;",
        "localparam int P=1; initial q=++P;",
        "initial q=(q+1)++;",
        "wire y; assign y=++q;",
        "wire [31:0] y; assign y=$bits(q++);",
        "initial q=$bits((q+1)++);",
        "initial @(q++) q=1;",
        "initial $monitor(q++);",
        "always_comb x=++q; initial q=0;",
        "logic [3:0] a[2]; initial q=a++;",
    ] {
        let src = format!("module m; int q,x; {body} endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), src.clone())], SystemVerilog, None)
                .and_then(|u| u.compile(Some("m")))
                .is_err(),
            "accepted {src}"
        );
    }
}

#[test]
fn a_width_query_does_not_claim_a_writer_or_subscribe_to_the_variable() {
    let source = "module m;
        logic [3:0] i;
        localparam int N=$bits(i++);
        int q;
        initial i=2;
        always_comb q=N+$bits(++i);
        endmodule";
    let plan = VerilogACompiler::default()
        .prepare_testbench_roots(&[("m.sv".into(), source.into())], SystemVerilog, None)
        .and_then(|u| u.compile(Some("m")))
        .unwrap()
        .digital;
    assert_eq!(plan.processes.len(), 2);
    assert!(
        plan.processes[1]
            .static_sensitivity
            .as_ref()
            .unwrap()
            .terms
            .is_empty()
    );
}
