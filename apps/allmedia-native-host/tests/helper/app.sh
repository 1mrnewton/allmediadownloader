#!/bin/sh
# Stands for the app, which the host starts without arguments: the test
# program again, playing the part of `the_app`.
exec "$HOST_TEST_PROGRAM" --exact the_app --nocapture
