# rspice-cloud-live

What the apps in a live session say to each other. `Host` and `Guest` hold each
side of a session: the shared documents, everybody's changes to them in one
order, and what is still on its way. They do no input or output and read no
clock. The app gives them every message that arrives and sends what they hand
out.

The server passes the messages on without reading them. The API's tests run
both sides against the real server.
