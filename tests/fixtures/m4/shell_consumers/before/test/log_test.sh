#!/bin/sh
. ../lib/log.sh

test_log() {
  [ "$(log hi)" = "[shop] hi" ]
}

test_log
