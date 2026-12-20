`timescale 1ns/1ps
module tb;
  reg clk;
  initial clk = 0;
  always #1 clk = ~clk;
endmodule
