`timescale 1ns/1ns
module tb(output reg clk); initial begin clk=0; #2 clk=1; #2 clk=0; end endmodule
