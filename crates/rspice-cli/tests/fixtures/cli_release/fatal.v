`timescale 1ns/1ps
module tb;
  reg clk;
  initial begin
    clk = 0;
    #1 clk = 1;
    #1 $fatal(1, "bad clock");
    #1 $display("unreachable");
  end
endmodule
