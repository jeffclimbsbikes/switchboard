# The network tests: see test/network/README.md. MAC=1 and ONLY=a,b are passed through.
.PHONY: network-test network-test-model
export MAC ONLY

network-test:
	@test/network/run.sh

network-test-model:
	@MODEL=1 ONLY=model test/network/run.sh
