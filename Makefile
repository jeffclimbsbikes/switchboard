# The network tests: see test/network/README.md. MAC=1, ONLY=a,b and ENGINE=ts are passed through.
.PHONY: network-test network-test-model
export MAC ONLY ENGINE

network-test:
	@test/network/run.sh

network-test-model:
	@MODEL=1 ONLY=model test/network/run.sh
