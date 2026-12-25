// IEEE 1364-2005 5.1.5, Table 5-6. Keep the variables at runtime so
// a constant folder cannot mask an execution-time signedness defect.
module top;
  reg [4:0] a, r5;
  reg signed [3:0] b;
  reg [7:0] c, r8;
  reg signed [5:0] d;
  reg signed [9:0] f;
  reg signed [7:0] h;
  reg signed [1:0] j;
  reg signed [72:0] k;
  reg [68:0] m;
  reg signed [79:0] q;
  reg [1:0] r2;
  reg [3:0] r4;
  initial begin
    a=31; b=-5; c=255; d=-2; f=-404; h=-7; j=-1;
    k=73'h1b2dd91fda977349ce1; m=69'h1bd9d7413d201fcabb;
    r2=d[3 +: 2] ** f; $display("%b",r2);
    q=(d || k[11 +: 23]) ** $signed(m); $display("%b",q);
    r8=c ** d; $display("%b",r8);
    r4=c[5:2] ** b; $display("%b",r4);
    r4=$signed(c[5:2] ** j); $display("%b",r4);
    r5=a ** k; $display("%b",r5);
    r5=a ** h; $display("%b",r5);
    r5=a ** $signed(c); $display("%b",r5);
    q=$signed(c) ** k; $display("%b",q);
    // Controls for X/Z propagation, zero, unity, parity and an unsigned
    // exponent sharing the same bits as signed -2.
    c=0; r8=c ** d; $display("%b",r8);
    c=1; r8=c ** d; $display("%b",r8);
    c=255; r8=$signed(c) ** d; $display("%b",r8);
    r8=c ** $unsigned(d); $display("%b",r8);
    c=8'bxz001100; r8=c ** d; $display("%b",r8);
    c=5; d=6'bx0zz10; r8=c ** d; $display("%b",r8);
    c=0; d=0; r8=c ** d; $display("%b",r8);
  end
endmodule
