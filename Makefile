APP := build/thedott.dev.app
PROFILE ?= release
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
IMAGE := build/thedott-$(VERSION).dmg

# Leaves the user’s name out of the paths that end up in the program.
export RUSTFLAGS := --remap-path-prefix=$(HOME)=~

.PHONY: build dist site run install docker-up docker-down

build:
	cargo build --profile $(PROFILE) --package thedott
	mkdir -p $(APP)/Contents/MacOS $(APP)/Contents/Resources
	cp target/$(PROFILE)/thedott $(APP)/Contents/MacOS/
	cp Resources/Info.plist $(APP)/Contents/
	cp Resources/AppIcon.icns Resources/edit $(APP)/Contents/Resources/
	python3 dev/licenses.py $(APP)/Contents/Resources/Licenses.txt
	codesign --force --sign - $(APP)

# The disk image to download, with the checksum of it.
dist: build
	rm -rf build/image $(IMAGE)
	mkdir -p build/image
	ditto $(APP) build/image/thedott.dev.app
	ln -s /Applications build/image/Applications
	hdiutil create -quiet -volname thedott.dev -srcfolder build/image -format ULFO $(IMAGE)
	rm -rf build/image
	cd build && shasum -a 256 $(notdir $(IMAGE)) > $(notdir $(IMAGE)).sha256

# The website with the disk image in it, ready to be uploaded as it is.
site: dist
	rm -rf build/site
	ditto site build/site
	mkdir -p build/site/downloads
	cp $(IMAGE) $(IMAGE).sha256 build/site/downloads/
	sed -i '' \
		-e 's|@DOWNLOAD@|downloads/$(notdir $(IMAGE))|g' \
		-e 's|@FILE@|$(notdir $(IMAGE))|g' \
		-e 's|@VERSION@|$(VERSION)|g' \
		-e "s|@SIZE@|$$(( $$(stat -f %z $(IMAGE)) / 1000000 )) MB|g" \
		-e "s|@SHA256@|$$(cut -d ' ' -f 1 $(IMAGE).sha256)|g" \
		build/site/index.html build/site/docs/index.html

run: build
	open $(APP)

install: build
	ditto $(APP) /Applications/thedott.dev.app

# A throwaway SSH server to connect to while developing. Needs `cp .env.sample .env` first.
docker-up:
	docker compose up -d --build

docker-down:
	docker compose down
