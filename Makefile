# Runs inside the dumbfw-build container (see scripts/docker.sh), with the
# parent folder (this checkout and leaven) at /src and a cache volume at /work.
WORK ?= /work
export WORK

.PHONY: all test vm device
all: test device

vm:
	sh vm/build.sh

test: vm
	sh vm/run.sh $(WORK)
	sh vm/run-keytest.sh $(WORK)
	sh vm/run-pid1.sh $(WORK)

device:
	sh device/build.sh
