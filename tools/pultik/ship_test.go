package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"gopkg.in/yaml.v3"
)

func TestTrainAppsResolvesATrain(t *testing.T) {
	var m manifest
	src := `
version_cmd: echo 4.0.0
platform: macos
channel: stable
apps:
  - app: pultik
    build: ./tools/dist-macos.sh pultik
    artifact: dist/Pultik.zip
  - app: workshop
    hold: true
    channel: beta
    artifact: dist/Workshop.zip
`
	if err := yaml.Unmarshal([]byte(src), &m); err != nil {
		t.Fatal(err)
	}
	apps, err := trainApps(m, "release.yaml", "")
	if err != nil {
		t.Fatal(err)
	}
	if len(apps) != 2 || apps[0].App != "pultik" || apps[1].App != "workshop" {
		t.Fatalf("apps = %+v", apps)
	}
	if apps[0].Platform != "macos" || apps[0].Channel != "stable" || apps[0].Name != "pultik" || apps[0].Audience != "public" {
		t.Fatalf("pultik did not inherit the top level: %+v", apps[0])
	}
	if !apps[1].Hold || apps[1].Channel != "beta" {
		t.Fatalf("workshop lost its own hold or channel: %+v", apps[1])
	}

	only, err := trainApps(m, "release.yaml", "workshop")
	if err != nil || len(only) != 1 || only[0].App != "workshop" {
		t.Fatalf("--app workshop = %+v, %v", only, err)
	}
	if _, err := trainApps(m, "release.yaml", "nope"); err == nil || !strings.Contains(err.Error(), "pultik, workshop") {
		t.Fatalf("an unknown --app must name the train's apps, got %v", err)
	}

	m.Apps[1].VersionCmd = "echo 0.1.0"
	if _, err := trainApps(m, "release.yaml", ""); err == nil {
		t.Fatal("an app with its own version on a train was accepted")
	}
}

func TestTrainAppsKeepsASingleAppManifest(t *testing.T) {
	apps, err := trainApps(manifest{App: "eve", Artifact: "dist/eve.zip"}, "release.yaml", "")
	if err != nil || len(apps) != 1 || apps[0].Name != "eve" || apps[0].Audience != "public" || apps[0].GitHubOrg != "" {
		t.Fatalf("apps = %+v, %v", apps, err)
	}
	if _, err := trainApps(manifest{App: "eve"}, "release.yaml", ""); err == nil {
		t.Fatal("a manifest without an artifact was accepted")
	}
}

func TestTrainAppsValidatesAudience(t *testing.T) {
	for _, tc := range []struct {
		name, audience, org string
		valid               bool
	}{
		{"default", "", "", true},
		{"public", "public", "", true},
		{"team", "team", "sample-team", true},
		{"unknown", "internal", "", false},
		{"missing org", "team", "", false},
		{"public org", "public", "sample-team", false},
		{"implicit public org", "", "sample-team", false},
		{"path", "team", "sample/team", false},
		{"double hyphen", "team", "sample--team", false},
		{"leading hyphen", "team", "-sample", false},
		{"trailing hyphen", "team", "sample-", false},
		{"too long", "team", strings.Repeat("a", 40), false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			m := manifest{App: "workshop", Artifact: "app.zip", Audience: tc.audience, GitHubOrg: tc.org}
			_, err := trainApps(m, "release.yaml", "")
			if (err == nil) != tc.valid {
				t.Fatalf("valid=%v, err=%v", tc.valid, err)
			}
		})
	}
	m := manifest{Audience: "team", GitHubOrg: "sample-team", Apps: []manifest{{App: "workshop", Artifact: "app.zip"}}}
	if _, err := trainApps(m, "release.yaml", ""); err == nil {
		t.Fatal("train-wide audience policy was accepted instead of per-app policy")
	}
}

func TestShipTeamCapabilityFailsClosedBeforeAnyUpload(t *testing.T) {
	for _, tc := range []struct {
		name string
		code int
		body string
	}{
		{"missing", 404, "not found"},
		{"server error", 500, "error"},
		{"redirect", 302, ""},
		{"html", 200, "<html>sign in</html>"},
		{"empty", 200, "{}"},
		{"malformed", 200, `{"version":`},
		{"wrong version", 200, `{"version":2,"team_access":true,"policies":{"workshop":{"audience":"team","github_org":"sample-team"}}}`},
		{"disabled", 200, `{"version":1,"team_access":false,"policies":{"workshop":{"audience":"team","github_org":"sample-team"}}}`},
		{"missing policy", 200, `{"version":1,"team_access":true,"policies":{}}`},
		{"wrong org", 200, `{"version":1,"team_access":true,"policies":{"workshop":{"audience":"team","github_org":"other-team"}}}`},
		{"wrong audience", 200, `{"version":1,"team_access":true,"policies":{"workshop":{"audience":"public","github_org":"sample-team"}}}`},
		{"trailing data", 200, `{"version":1,"team_access":true,"policies":{"workshop":{"audience":"team","github_org":"sample-team"}}} {}`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			requests := 0
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				requests++
				if r.Method != http.MethodGet || r.URL.Path != "/api/releases/capabilities" || r.Header.Get("Authorization") != "Bearer fixture-publisher" {
					t.Errorf("unexpected request: %s %s", r.Method, r.URL.Path)
				}
				w.WriteHeader(tc.code)
				_, _ = io.WriteString(w, tc.body)
			}))
			defer server.Close()
			t.Setenv("PULTIK_BASE", server.URL)
			t.Setenv("PULTIK_TOKEN", "fixture-publisher")
			dir := t.TempDir()
			file := filepath.Join(dir, "release.yaml")
			body := "version: 1.0.0\napps:\n  - app: public-app\n    artifact: missing.zip\n  - app: workshop\n    artifact: missing.zip\n    audience: team\n    github_org: sample-team\n"
			if err := os.WriteFile(file, []byte(body), 0o600); err != nil {
				t.Fatal(err)
			}
			err := ship([]string{"-f", file, "--skip-build", "--allow-overwrite", "--notes", "fixture notes", "--yes"})
			if err == nil || !strings.Contains(err.Error(), "team audience unsupported") || requests != 1 {
				t.Fatalf("err=%v, requests=%d; must refuse the whole train before artifact resolution/upload", err, requests)
			}
		})
	}
	t.Run("transport error", func(t *testing.T) {
		server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
		server.Close()
		t.Setenv("PULTIK_BASE", server.URL)
		t.Setenv("PULTIK_TOKEN", "fixture-publisher")
		if err := requireTeamAudience(manifest{App: "workshop", Audience: "team", GitHubOrg: "sample-team"}); err == nil {
			t.Fatal("transport failure was accepted")
		}
	})
}

func TestShipPropagatesAudienceAndKeepsHeldAndDryRuns(t *testing.T) {
	for _, tc := range []struct {
		name, audience string
		held, dryRun   bool
	}{
		{"public", "public", false, false},
		{"team", "team", false, false},
		{"dry run", "team", false, true},
		{"held team", "team", true, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var uploaded release
			capabilities, artifacts, metadata := 0, 0, 0
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Header.Get("Authorization") != "Bearer fixture-publisher" {
					t.Errorf("publisher request missing bearer: %s", r.URL.Path)
				}
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/api/releases/capabilities":
					capabilities++
					_, _ = io.WriteString(w, `{"version":1,"team_access":true,"audience":["public","team"],"github_org":"sample-team","policies":{"workshop":{"audience":"team","github_org":"sample-team"}}}`)
				case r.Method == http.MethodPut && strings.Contains(r.URL.Path, "/artifact/"):
					artifacts++
					payload, _ := io.ReadAll(r.Body)
					if string(payload) != "fixture artifact" {
						t.Errorf("artifact=%q", payload)
					}
				case r.Method == http.MethodPut && r.URL.Path == "/api/releases/workshop/1.0.0":
					metadata++
					if err := json.NewDecoder(r.Body).Decode(&uploaded); err != nil {
						t.Error(err)
					}
				default:
					t.Errorf("unexpected request %s %s", r.Method, r.URL.Path)
					w.WriteHeader(404)
				}
			}))
			defer server.Close()
			t.Setenv("PULTIK_BASE", server.URL)
			t.Setenv("PULTIK_TOKEN", "fixture-publisher")
			dir := t.TempDir()
			if err := os.WriteFile(filepath.Join(dir, "app.zip"), []byte("fixture artifact"), 0o600); err != nil {
				t.Fatal(err)
			}
			m := manifest{App: "workshop", Artifact: "app.zip", Audience: tc.audience, Hold: tc.held}
			if tc.held {
				if err := os.Remove(filepath.Join(dir, "app.zip")); err != nil {
					t.Fatal(err)
				}
				m.Build = "printf 'fixture artifact' > app.zip"
			}
			if tc.audience == "team" {
				m.GitHubOrg = "sample-team"
			}
			apps, err := trainApps(m, "release.yaml", "")
			if err != nil {
				t.Fatal(err)
			}
			o := shipOpts{allowOverwrite: true, notesGiven: true, notesMode: "fixture notes", yes: true, dryRun: tc.dryRun}
			job, err := prepareShip(apps[0], "1.0.0", dir, o)
			if err != nil {
				t.Fatal(err)
			}
			result, err := publishShip(job, "1.0.0", dir, o)
			if err != nil {
				t.Fatal(err)
			}
			if result.Audience != tc.audience || result.GitHubOrg != m.GitHubOrg || result.Held != tc.held || result.DryRun != tc.dryRun || result.Sha256 == "" {
				t.Fatalf("result=%+v", result)
			}
			encoded, err := json.Marshal(result)
			if err != nil {
				t.Fatal(err)
			}
			var decoded map[string]json.RawMessage
			if err := json.Unmarshal(encoded, &decoded); err != nil {
				t.Fatal(err)
			}
			if string(decoded["audience"]) != `"`+tc.audience+`"` || (len(decoded["github_org"]) > 0) != (tc.audience == "team") {
				t.Fatalf("audience keys missing or incorrect in JSON: %s", encoded)
			}
			if tc.held || tc.dryRun {
				if artifacts != 0 || metadata != 0 {
					t.Fatalf("held/dry run uploaded: artifacts=%d metadata=%d", artifacts, metadata)
				}
			} else if artifacts != 1 || metadata != 1 || uploaded.Audience != tc.audience || uploaded.GitHubOrg != m.GitHubOrg {
				t.Fatalf("artifacts=%d metadata=%d release=%+v", artifacts, metadata, uploaded)
			}
			wantCapabilities := 0
			if tc.audience == "team" && !tc.held {
				wantCapabilities = 1
			}
			if capabilities != wantCapabilities {
				t.Fatalf("capabilities=%d, want=%d", capabilities, wantCapabilities)
			}
		})
	}
}

func TestTeamPublisherReadsAreSeparateFromPublicReads(t *testing.T) {
	publisherReads, publicReads := 0, 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/api/releases/publisher" {
			publisherReads++
			if r.Header.Get("Authorization") != "Bearer fixture-publisher" {
				t.Error("publisher inventory missing bearer")
			}
			_, _ = io.WriteString(w, `{"apps":[{"id":"workshop","releases":[{"version":"0.9.0","ts":10,"commit":"old"},{"version":"1.0.0","ts":20,"commit":"current"}]}]}`)
			return
		}
		publicReads++
		if r.Header.Get("Authorization") != "" {
			t.Error("publisher bearer leaked to reader path")
		}
		switch r.URL.Path {
		case "/api/releases":
			_, _ = io.WriteString(w, `{"apps":[{"id":"sample","releases":[{"version":"1.0.0"}]}]}`)
		case "/api/releases/sample/latest":
			_, _ = io.WriteString(w, `{"app":"sample","version":"1.0.0","commit":"public"}`)
		default:
			t.Errorf("unexpected reader path %s", r.URL.Path)
			w.WriteHeader(404)
		}
	}))
	defer server.Close()
	t.Setenv("PULTIK_BASE", server.URL)
	t.Setenv("PULTIK_TOKEN", "fixture-publisher")
	if !alreadyShipped("workshop", "1.0.0", "team") || alreadyShipped("workshop", "2.0.0", "team") {
		t.Fatal("team overwrite state did not use publisher inventory")
	}
	if latest := lastShipped("workshop", "team"); latest.Commit != "current" {
		t.Fatalf("latest=%+v", latest)
	}
	if !alreadyShipped("sample", "1.0.0") || lastShipped("sample").Commit != "public" {
		t.Fatal("legacy public reads changed")
	}
	if publisherReads != 3 || publicReads != 2 {
		t.Fatalf("publisher=%d public=%d", publisherReads, publicReads)
	}
}

func TestTrainAppsAcceptsUpdateFilesPerApp(t *testing.T) {
	var m manifest
	src := `
version: 1.0.0
apps:
  - app: desktop
    artifact: release/*.zip
    update_files: [release/latest-mac.yml, release/*.zip.blockmap]
  - app: cli
    artifact: dist/cli.tar.gz
`
	if err := yaml.Unmarshal([]byte(src), &m); err != nil {
		t.Fatal(err)
	}
	apps, err := trainApps(m, "release.yaml", "")
	if err != nil {
		t.Fatal(err)
	}
	if got := strings.Join(apps[0].UpdateFiles, ","); got != "release/latest-mac.yml,release/*.zip.blockmap" || len(apps[1].UpdateFiles) != 0 {
		t.Fatalf("update_files = %q / %q", apps[0].UpdateFiles, apps[1].UpdateFiles)
	}

	top := manifest{UpdateFiles: []string{"x.yml"}, Apps: []manifest{{App: "desktop", Artifact: "app.zip"}}}
	if _, err := trainApps(top, "release.yaml", ""); err == nil || !strings.Contains(err.Error(), "update_files") {
		t.Fatalf("a train-wide update_files was accepted: %v", err)
	}
	for _, bad := range []string{"", "  ", "release/[.yml"} {
		if _, err := trainApps(manifest{App: "desktop", Artifact: "app.zip", UpdateFiles: []string{bad}}, "release.yaml", ""); err == nil {
			t.Fatalf("pattern %q was accepted", bad)
		}
	}
}

func TestResolveUpdateFilesRefusesBeforeUpload(t *testing.T) {
	for _, tc := range []struct {
		name     string
		files    []string
		patterns []string
		audience string
		want     string
	}{
		{"no match", []string{"latest-mac.yml"}, []string{"latest-mac.yml", "*.blockmap"}, "", `"*.blockmap" matches no file`},
		{"artifact name", []string{"app.zip"}, []string{"*.zip"}, "", "would replace the artifact"},
		{"release.json", []string{"out/release.json"}, []string{"out/*.json"}, "", "would replace the release metadata"},
		{"icon", []string{"out/icon.png"}, []string{"out/*.png"}, "", "would replace the icon"},
		{"team index", []string{"out/index.html"}, []string{"out/*.html"}, "team", "index page"},
		{"invalid name", []string{"out/latest mac.yml"}, []string{"out/*.yml"}, "", "only accepts names matching"},
		{"hidden name", []string{"out/.latest.yml"}, []string{"out/.*.yml"}, "", "only accepts names matching"},
		{"same file twice", []string{"latest-mac.yml"}, []string{"latest-mac.yml", "*.yml"}, "", "would both upload as latest-mac.yml"},
		{"same base name", []string{"a/latest-mac.yml", "b/latest-mac.yml"}, []string{"*/latest-mac.yml"}, "", "would both upload as latest-mac.yml"},
		{"directory", []string{"out/feed/x"}, []string{"out/feed"}, "", "not a file"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			for _, f := range append([]string{"app.zip"}, tc.files...) {
				path := filepath.Join(dir, f)
				if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(path, []byte("x"), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			m := manifest{App: "desktop", Artifact: "app.zip", UpdateFiles: tc.patterns, Audience: tc.audience}
			if _, err := resolveUpdateFiles(dir, m, "app.zip"); err == nil || !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("err = %v, want %q", err, tc.want)
			}
		})
	}

	// A pattern that matches nothing fails the whole ship before any upload
	// (the overwrite check may read the inventory; that GET is not an upload).
	requests := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			requests++
		}
		w.Write([]byte(`{"apps":[]}`)) // the inventory: nothing shipped yet
	}))
	defer server.Close()
	t.Setenv("PULTIK_BASE", server.URL)
	t.Setenv("PULTIK_TOKEN", "fixture-publisher")
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "app.zip"), []byte("fixture artifact"), 0o600); err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(dir, "release.yaml")
	if err := os.WriteFile(file, []byte("version: 1.0.0\napp: desktop\nartifact: app.zip\nupdate_files: [latest-mac.yml]\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	err := ship([]string{"-f", file, "--skip-build", "--allow-overwrite", "--notes", "fixture notes", "--yes"})
	if err == nil || !strings.Contains(err.Error(), `"latest-mac.yml" matches no file`) || requests != 0 {
		t.Fatalf("err=%v, requests=%d; a missing update file must fail before any upload", err, requests)
	}
}

// A train stages every app before it uploads any: the second app's missing
// feed fails the ship while the first app is not on the counter.
func TestShipTrainChecksEveryAppBeforeAnyUpload(t *testing.T) {
	uploads := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			uploads++
		}
		w.Write([]byte(`{"apps":[]}`)) // the inventory: nothing shipped yet
	}))
	defer server.Close()
	t.Setenv("PULTIK_BASE", server.URL)
	t.Setenv("PULTIK_TOKEN", "fixture-publisher")
	dir := t.TempDir()
	for _, name := range []string{"first.zip", "second.zip"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("fixture artifact"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	file := filepath.Join(dir, "release.yaml")
	body := "version: 1.0.0\napps:\n  - app: first\n    artifact: first.zip\n  - app: second\n    artifact: second.zip\n    update_files: [latest-mac.yml]\n"
	if err := os.WriteFile(file, []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
	err := ship([]string{"-f", file, "--skip-build", "--allow-overwrite", "--notes", "fixture notes", "--yes"})
	if err == nil || !strings.Contains(err.Error(), `"latest-mac.yml" matches no file`) || uploads != 0 {
		t.Fatalf("err=%v, uploads=%d; the second app's missing feed must fail before the first app uploads", err, uploads)
	}
}

// The updater guard fails closed: an unreadable inventory stops the ship
// before any upload, since it cannot prove the version is new.
func TestShipUpdaterStopsOnUnreadableInventory(t *testing.T) {
	for _, answer := range []struct {
		status int
		body   string
	}{{http.StatusBadGateway, ""}, {http.StatusOK, "{}"}, {http.StatusOK, "null"}, {http.StatusOK, `{"apps":null}`}, {http.StatusOK, `{"apps":[]} trailing`}} {
		t.Run(fmt.Sprintf("%d %s", answer.status, answer.body), func(t *testing.T) {
			shipUpdaterAgainstInventory(t, answer.status, answer.body)
		})
	}
}

func shipUpdaterAgainstInventory(t *testing.T, status int, inventory string) {
	uploads := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			uploads++
		}
		w.WriteHeader(status)
		w.Write([]byte(inventory))
	}))
	defer server.Close()
	t.Setenv("PULTIK_BASE", server.URL)
	t.Setenv("PULTIK_TOKEN", "fixture-publisher")
	dir := t.TempDir()
	for _, name := range []string{"app.zip", "latest-mac.yml"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("fixture"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	file := filepath.Join(dir, "release.yaml")
	if err := os.WriteFile(file, []byte("version: 1.0.0\napp: desktop\nartifact: app.zip\nupdate_files: [latest-mac.yml]\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, flags := range [][]string{{}, {"--allow-overwrite"}} {
		args := append([]string{"-f", file, "--skip-build", "--notes", "fixture notes", "--yes"}, flags...)
		err := ship(args)
		if err == nil || !strings.Contains(err.Error(), "cannot read the counter's inventory") || uploads != 0 {
			t.Fatalf("flags %v: err=%v, uploads=%d; an unreadable inventory must stop an updater release", flags, err, uploads)
		}
	}
}

// A train uploads the bytes it checked: a later app's build that deletes or
// rewrites an earlier app's output does not change what that app ships.
func TestShipTrainUploadsStagedCopies(t *testing.T) {
	bodies := map[string]string{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			w.Write([]byte(`{"apps":[]}`))
			return
		}
		raw, _ := io.ReadAll(r.Body)
		bodies[r.URL.Path] = string(raw)
	}))
	defer server.Close()
	t.Setenv("PULTIK_BASE", server.URL)
	t.Setenv("PULTIK_TOKEN", "fixture-publisher")
	dir := t.TempDir()
	file := filepath.Join(dir, "release.yaml")
	body := "version: 1.0.0\napps:\n" +
		"  - app: first\n    artifact: out/first.zip\n    update_files: [out/first.yml]\n    build: mkdir -p out && printf first-zip > out/first.zip && printf first-feed > out/first.yml\n" +
		"  - app: second\n    artifact: out/second.zip\n    build: rm -rf out && mkdir -p out && printf second-zip > out/second.zip\n"
	if err := os.WriteFile(file, []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ship([]string{"-f", file, "--notes", "fixture notes", "--yes"}); err != nil {
		t.Fatal(err)
	}
	if got := bodies["/api/releases/first/1.0.0/artifact/first.zip"]; got != "first-zip" {
		t.Fatalf("first.zip uploaded %q; want the staged bytes", got)
	}
	if got := bodies["/api/releases/first/1.0.0/artifact/first.yml"]; got != "first-feed" {
		t.Fatalf("first.yml uploaded %q; want the staged bytes", got)
	}
	if got := bodies["/api/releases/second/1.0.0/artifact/second.zip"]; got != "second-zip" {
		t.Fatalf("second.zip uploaded %q", got)
	}
}

// --allow-overwrite never replaces a published version of an app with
// update_files: its feed and zip would change under live updaters.
func TestShipRefusesOverwriteWithUpdateFiles(t *testing.T) {
	uploads := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			uploads++
			return
		}
		w.Header().Set("Content-Type", "application/json")
		w.Write([]byte(`{"apps":[{"id":"desktop","releases":[{"app":"desktop","version":"1.0.0"}]}]}`))
	}))
	defer server.Close()
	t.Setenv("PULTIK_BASE", server.URL)
	t.Setenv("PULTIK_TOKEN", "fixture-publisher")
	dir := t.TempDir()
	for _, name := range []string{"app.zip", "latest-mac.yml"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("fixture"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	file := filepath.Join(dir, "release.yaml")
	if err := os.WriteFile(file, []byte("version: 1.0.0\napp: desktop\nartifact: app.zip\nupdate_files: [latest-mac.yml]\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	err := ship([]string{"-f", file, "--skip-build", "--allow-overwrite", "--notes", "fixture notes", "--yes"})
	if err == nil || !strings.Contains(err.Error(), "never replaced in place") || uploads != 0 {
		t.Fatalf("err=%v, uploads=%d; an updater release must not be overwritten in place", err, uploads)
	}
}

func TestShipUploadsUpdateFilesBeforeReleaseJSON(t *testing.T) {
	for _, dryRun := range []bool{false, true} {
		var order []string
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.Method == http.MethodGet && r.URL.Path == "/api/releases" {
				w.Write([]byte(`{"apps":[]}`)) // the overwrite check's inventory read: nothing shipped yet
				return
			}
			if r.Method != http.MethodPut {
				t.Errorf("unexpected request %s %s", r.Method, r.URL.Path)
				w.WriteHeader(404)
				return
			}
			switch name := strings.TrimPrefix(r.URL.Path, "/api/releases/desktop/1.0.0"); name {
			case "":
				order = append(order, "release.json")
			default:
				order = append(order, strings.TrimPrefix(name, "/artifact/"))
			}
		}))
		t.Setenv("PULTIK_BASE", server.URL)
		t.Setenv("PULTIK_TOKEN", "fixture-publisher")
		dir := t.TempDir()
		// The build writes the update files, so they only exist once it ran.
		m := manifest{
			App: "desktop", Artifact: "release/*.zip", IconFile: "icon.png",
			Build:       "mkdir -p release && printf zip > release/App-1.0.0-mac.zip && printf feed > release/latest-mac.yml && printf map > release/App-1.0.0-mac.zip.blockmap",
			UpdateFiles: []string{"release/latest-mac.yml", "release/*.zip.blockmap"},
		}
		if err := os.WriteFile(filepath.Join(dir, "icon.png"), []byte("png"), 0o600); err != nil {
			t.Fatal(err)
		}
		apps, err := trainApps(m, "release.yaml", "")
		if err != nil {
			t.Fatal(err)
		}
		o := shipOpts{allowOverwrite: true, notesGiven: true, notesMode: "fixture notes", yes: true, dryRun: dryRun}
		job, err := prepareShip(apps[0], "1.0.0", dir, o)
		if err != nil {
			t.Fatal(err)
		}
		result, err := publishShip(job, "1.0.0", dir, o)
		server.Close()
		if err != nil {
			t.Fatal(err)
		}
		if len(result.UpdateFiles) != 2 || result.UpdateFiles[0].Name != "latest-mac.yml" || result.UpdateFiles[0].Size != 4 || result.UpdateFiles[1].Name != "App-1.0.0-mac.zip.blockmap" {
			t.Fatalf("result update files = %+v", result.UpdateFiles)
		}
		encoded, err := json.Marshal(result)
		if err != nil {
			t.Fatal(err)
		}
		if !strings.Contains(string(encoded), `"update_files":[{"name":"latest-mac.yml","size":4,`) {
			t.Fatalf("update files missing from the JSON result: %s", encoded)
		}
		want := "App-1.0.0-mac.zip,latest-mac.yml,App-1.0.0-mac.zip.blockmap,icon.png,release.json"
		if dryRun {
			want = ""
		}
		if got := strings.Join(order, ","); got != want {
			t.Fatalf("dry run %v: upload order = %q, want %q (release.json last)", dryRun, got, want)
		}
	}
}
