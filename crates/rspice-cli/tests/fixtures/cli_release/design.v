`timescale 1ns/1ps
`include "source.vh"
module passthrough(input wire in, output wire out);
  assign out = in;
endmodule
