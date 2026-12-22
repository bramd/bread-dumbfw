# Runs inside the dumbfw-build container (see scripts/docker.sh), with this
# checkout at /src and a cache volume at /work.
WORK ?= /work
export WORK

.PHONY: all check test vm device
all: check test device

check:
	sh scripts/check.sh

vm:
	sh vm/build.sh

# All VM tests side by side; TESTS picks some, e.g. make test TESTS="pid1-slots dumbfw".
test: vm
	python3 scripts/drain.py --test
	sh vm/run-all.sh $(WORK) $(TESTS)

device:
	sh device/build.sh
