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
  reg [11:0] e; reg [3:0] g; reg i; reg [6:0] r;
  reg signed [79:0] q;
  reg [1:0] r2;
  reg [3:0] r4;
  initial begin
    a=31; b=-5; c=255; d=-2; f=-404; h=-7; j=-1;
    k=73'h1b2dd91fda977349ce1; m=69'h1bd9d7413d201fcabb;
    e=235; g=4'bxz10; i=1'bx;
    q=($unsigned(((d[3 +: 2] ** f) <= (g === e))) === ((c[5:2] ? {i, k} : (e ** h)) !== ((j + b[1]) == (b[1] + e)))); $display("%b",q);
    q=((d || k[11 +: 23]) ** $signed(m)); $display("%b",q);
    q=((c ** d) >= (d[3 +: 2] == d[3 +: 2])); $display("%b",q);
    q=((j ? (h - f) : $signed(a)) >> ((c[5:2] ** b) && (e + $signed(c)))); $display("%b",q);
    q=($signed((c[5:2] ** j)) - ((| $signed(c)) / (e ? e : g))); $display("%b",q);
    q=(($unsigned(b) ? (c[5:2] >> d) : (a[1] * i)) >= ((& e) === (a ** k))); $display("%b",q);
    r=(((a ** h) ~^ ($unsigned(b) | a)) > ((a << h) == (f || c))); $display("%b",r);
    r=((($signed(h) >= (c[5:2] !== f)) >>> ({f, b[1]} >> (a ** $signed(c)))) - (((e <= e) / (a[1] ** $unsigned(b))) | ((c ? b[1] : f) <= (b / d[3 +: 2])))); $display("%b",r);
    q=(($signed(c) ** k) - $signed(m)); $display("%b",q);
  end
endmodule
