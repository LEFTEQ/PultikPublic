package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

// shrinkUploadLimits scales the upload bounds down for one test and returns
// the buffer the progress lines land in.
func shrinkUploadLimits(t *testing.T, stall, header, progress time.Duration) *bytes.Buffer {
	t.Helper()
	prevStall, prevHeader, prevProgress, prevOut := uploadStallLimit, uploadHeaderLimit, uploadProgressEvery, progressOut
	var out bytes.Buffer
	uploadStallLimit, uploadHeaderLimit, uploadProgressEvery, progressOut = stall, header, progress, &out
	t.Cleanup(func() {
		uploadStallLimit, uploadHeaderLimit, uploadProgressEvery, progressOut = prevStall, prevHeader, prevProgress, prevOut
	})
	return &out
}

// pacedReader hands out at most chunk bytes per read, each after a pause:
// an uplink that is slow but never stops.
type pacedReader struct {
	left, chunk int
	pause       time.Duration
}

func (r *pacedReader) Read(p []byte) (int, error) {
	if r.left == 0 {
		return 0, io.EOF
	}
	time.Sleep(r.pause)
	n := min(len(p), r.chunk, r.left)
	clear(p[:n])
	r.left -= n
	return n, nil
}

// zeroReader is an endless body.
type zeroReader struct{}

func (zeroReader) Read(p []byte) (int, error) {
	clear(p)
	return len(p), nil
}

func TestUploadSlowButSteadySucceeds(t *testing.T) {
	// The whole upload outlasts both bounds; no single pause reaches the stall bound.
	out := shrinkUploadLimits(t, 300*time.Millisecond, 300*time.Millisecond, 100*time.Millisecond)
	const size = 256 << 10
	received := make(chan int64, 1)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		n, _ := io.Copy(io.Discard, r.Body)
		received <- n
		w.WriteHeader(http.StatusCreated)
	}))
	defer server.Close()
	req, err := http.NewRequest(http.MethodPut, server.URL, &pacedReader{left: size, chunk: 32 << 10, pause: 80 * time.Millisecond})
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = size
	start := time.Now()
	if err := doUpload(req); err != nil {
		t.Fatalf("slow upload failed after %s: %v", time.Since(start), err)
	}
	if elapsed := time.Since(start); elapsed < uploadStallLimit {
		t.Fatalf("upload took %s, too fast to prove there is no overall deadline", elapsed)
	}
	if n := <-received; n != size {
		t.Fatalf("server received %d bytes, want %d", n, size)
	}
	if progress := out.String(); !strings.Contains(progress, "MB/s") || !strings.Contains(progress, "left") {
		t.Fatalf("no progress line on progressOut: %q", progress)
	}
}

func TestUploadStalledFailsWithTheStallError(t *testing.T) {
	shrinkUploadLimits(t, 300*time.Millisecond, 10*time.Second, time.Minute)
	release := make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// The uplink dies after a kilobyte: the server stops reading.
		_, _ = io.CopyN(io.Discard, r.Body, 1<<10)
		<-release
	}))
	defer server.Close()
	defer close(release)
	// Far more than both loopback socket buffers hold, so the client has to block.
	const size = 64 << 20
	req, err := http.NewRequest(http.MethodPut, server.URL, io.LimitReader(zeroReader{}, size))
	if err != nil {
		t.Fatal(err)
	}
	req.ContentLength = size
	start := time.Now()
	err = doUpload(req)
	if !errors.Is(err, errUploadStalled) {
		t.Fatalf("err = %v, want the stall error", err)
	}
	if !strings.Contains(err.Error(), "of 64.0 MB sent at") || !strings.Contains(err.Error(), "MB/s") {
		t.Fatalf("stall error names neither MB sent nor rate: %v", err)
	}
	if elapsed := time.Since(start); elapsed > 5*time.Second {
		t.Fatalf("stall took %s to surface", elapsed)
	}
}

func TestUploadServerThatNeverAnswersHitsTheHeaderTimeout(t *testing.T) {
	shrinkUploadLimits(t, 10*time.Second, 300*time.Millisecond, time.Minute)
	release := make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.Copy(io.Discard, r.Body)
		<-release
	}))
	defer server.Close()
	defer close(release)
	req, err := http.NewRequest(http.MethodPut, server.URL, strings.NewReader("fixture artifact"))
	if err != nil {
		t.Fatal(err)
	}
	err = doUpload(req)
	if err == nil || errors.Is(err, errUploadStalled) {
		t.Fatalf("err = %v, want the header timeout", err)
	}
	if !strings.Contains(err.Error(), "timeout awaiting response headers") || !strings.Contains(err.Error(), "did not answer within 300ms") {
		t.Fatalf("err = %v, want the header timeout after the whole body", err)
	}
}

// shrinkPublishRetries scales the waits for a release down for one test.
func shrinkPublishRetries(t *testing.T, fallback, limit time.Duration) {
	t.Helper()
	prevDefault, prevLimit := publishRetryDefault, publishRetryLimit
	publishRetryDefault, publishRetryLimit = fallback, limit
	t.Cleanup(func() { publishRetryDefault, publishRetryLimit = prevDefault, prevLimit })
}

// shelfAnswer is one answer to a PUT.
type shelfAnswer struct {
	status           int
	retryAfter, body string
}

// fakeShelf is an empty shelf that takes every PUT, except that a path in
// answers gets those in turn, the last one again and again.
type fakeShelf struct {
	answers map[string][]shelfAnswer
	order   []string            // the PUT paths, as they came
	bodies  map[string][]string // what each path was sent
}

func (s *fakeShelf) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method == http.MethodGet {
		_, _ = w.Write([]byte(`{"apps":[]}`))
		return
	}
	path := strings.TrimPrefix(r.URL.Path, "/api/releases/")
	raw, _ := io.ReadAll(r.Body)
	if s.bodies == nil {
		s.bodies = map[string][]string{}
	}
	s.order, s.bodies[path] = append(s.order, path), append(s.bodies[path], string(raw))
	answers := s.answers[path]
	if len(answers) == 0 {
		return
	}
	answer := answers[min(len(s.bodies[path]), len(answers))-1]
	if answer.retryAfter != "" {
		w.Header().Set("Retry-After", answer.retryAfter)
	}
	w.WriteHeader(answer.status)
	_, _ = w.Write([]byte(answer.body))
}

// shipTo runs `pultik ship` of the manifest against the shelf, with app.zip as
// every app's artifact, and returns the progress lines.
func shipTo(t *testing.T, shelf *fakeShelf, manifest string, flags ...string) (string, error) {
	t.Helper()
	progress := shrinkUploadLimits(t, 10*time.Second, 10*time.Second, time.Minute)
	prevOut := uiOut
	t.Cleanup(func() { uiOut = prevOut })
	server := httptest.NewServer(shelf)
	defer server.Close()
	t.Setenv("PULTIK_BASE", server.URL)
	t.Setenv("PULTIK_TOKEN", "fixture-publisher")
	dir := t.TempDir()
	file := filepath.Join(dir, "release.yaml")
	for path, body := range map[string]string{file: manifest, filepath.Join(dir, "app.zip"): "fixture artifact"} {
		if err := os.WriteFile(path, []byte(body), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	err := ship(append([]string{"-f", file, "--notes", "fixture notes", "--yes"}, flags...))
	return progress.String(), err
}

const oneApp = "version: 1.0.0\napp: desktop\nartifact: app.zip\n"

// The shelf answers 503 while it still takes the release in, and its proxy 502
// or 504 while the shelf restarts: the same release.json goes again each time.
func TestShipSendsTheSameReleaseAgainUntilItIsOut(t *testing.T) {
	shrinkPublishRetries(t, 10*time.Millisecond, time.Minute)
	shelf := &fakeShelf{answers: map[string][]shelfAnswer{"desktop/1.0.0": {
		{status: 503, retryAfter: "1", body: "desktop 1.0.0 is not out yet\nit goes on by itself\n"},
		{status: 502, body: "<html>\r\n<head><title>502 Bad Gateway</title></head>\r\n</html>\r\n"},
		{status: 504},
		{status: 200, body: `{"ok":true}`},
	}}}
	start := time.Now()
	progress, err := shipTo(t, shelf, oneApp)
	if err != nil {
		t.Fatal(err)
	}
	if elapsed := time.Since(start); elapsed < time.Second {
		t.Fatalf("shipped after %s, before the Retry-After of 1 s was over", elapsed)
	}
	sent := shelf.bodies["desktop/1.0.0"]
	if len(sent) != 4 || sent[0] == "" || sent[1] != sent[0] || sent[2] != sent[0] || sent[3] != sent[0] {
		t.Fatalf("release.json bodies = %q, want the same one four times", sent)
	}
	if n := len(shelf.bodies["desktop/1.0.0/artifact/app.zip"]); n != 1 {
		t.Fatalf("the artifact was uploaded %d times, want once", n)
	}
	lines := strings.Split(strings.TrimSpace(progress), "\n")
	if len(lines) != 3 || !strings.Contains(lines[0], "again in 1s") ||
		!strings.Contains(lines[0], "503 Service Unavailable: desktop 1.0.0 is not out yet it goes on by itself") ||
		!strings.Contains(lines[1], "502 Bad Gateway") || strings.Contains(lines[1], "<html>") || !strings.Contains(lines[2], "504 Gateway Timeout") {
		t.Fatalf("progress = %q, want one line per wait with the shelf's answer", progress)
	}
}

func TestRetryAfterIsHonouredWithinTheCap(t *testing.T) {
	now := time.Date(2026, 12, 28, 12, 0, 0, 0, time.UTC)
	for header, want := range map[string]time.Duration{
		"10": 10 * time.Second,
		now.Add(25 * time.Second).Format(http.TimeFormat): 25 * time.Second,
		"3600":                 publishRetryCap,
		"99999999999999999999": publishRetryDefault,
		now.AddDate(1, 0, 0).Format(http.TimeFormat): publishRetryCap,
		"":     publishRetryDefault,
		"soon": publishRetryDefault,
		"0":    publishRetryDefault,
		"-5":   publishRetryDefault,
		now.Add(-time.Hour).Format(http.TimeFormat): publishRetryDefault,
	} {
		if got := retryWait(header, now); got != want {
			t.Errorf("Retry-After %q waits %s, want %s", header, got, want)
		}
	}
}

func TestShipStopsWaitingAtTheOverallLimit(t *testing.T) {
	shrinkPublishRetries(t, 50*time.Millisecond, 300*time.Millisecond)
	shelf := &fakeShelf{answers: map[string][]shelfAnswer{"desktop/1.0.0": {
		{status: 502, body: "the first answer"},
		{status: 503, body: "the last answer"},
	}}}
	start := time.Now()
	_, err := shipTo(t, shelf, oneApp)
	if err == nil || !strings.Contains(err.Error(), "503 Service Unavailable: the last answer") ||
		!strings.Contains(err.Error(), "files are uploaded") || !strings.Contains(err.Error(), "same ship again is safe") {
		t.Fatalf("err = %v, want the last answer and that the same ship can run again", err)
	}
	if n := len(shelf.bodies["desktop/1.0.0"]); n < 3 {
		t.Fatalf("release.json was sent %d times before the limit", n)
	}
	if elapsed := time.Since(start); elapsed > 5*time.Second {
		t.Fatalf("the limit took %s to end the ship", elapsed)
	}
}

// Any other answer is final. A 409 above all: another build is published under
// that version.
func TestShipTakesEveryOtherAnswerAsFinal(t *testing.T) {
	shrinkPublishRetries(t, 10*time.Millisecond, time.Minute)
	for _, status := range []int{400, 401, 404, 409, 413, 500} {
		shelf := &fakeShelf{answers: map[string][]shelfAnswer{"desktop/1.0.0": {{status: status, retryAfter: "1", body: "no"}, {status: 200}}}}
		progress, err := shipTo(t, shelf, oneApp)
		if err == nil || !strings.HasPrefix(err.Error(), strconv.Itoa(status)+" ") {
			t.Errorf("%d: err = %v, want the shelf's answer", status, err)
		}
		if n := len(shelf.bodies["desktop/1.0.0"]); n != 1 || progress != "" {
			t.Errorf("%d: release.json was sent %d times, progress %q; want once and no wait", status, n, progress)
		}
	}
}

func TestShipDoesNotRetryAFileUpload(t *testing.T) {
	shrinkPublishRetries(t, 10*time.Millisecond, time.Minute)
	shelf := &fakeShelf{answers: map[string][]shelfAnswer{"desktop/1.0.0/artifact/app.zip": {{status: 503, body: "down"}, {status: 200}}}}
	_, err := shipTo(t, shelf, oneApp)
	if err == nil || err.Error() != "503 Service Unavailable: down" || len(shelf.order) != 1 {
		t.Fatalf("err = %v after %q, want the first answer to a file upload to be final", err, shelf.order)
	}
}

// Under --json stdout is the result object alone, also when the ship waited.
func TestShipJSONKeepsWaitsOffStdout(t *testing.T) {
	shrinkPublishRetries(t, 10*time.Millisecond, time.Minute)
	stdout, err := os.Create(filepath.Join(t.TempDir(), "stdout"))
	if err != nil {
		t.Fatal(err)
	}
	defer stdout.Close()
	prev := os.Stdout
	os.Stdout = stdout
	defer func() { os.Stdout = prev }()
	shelf := &fakeShelf{answers: map[string][]shelfAnswer{"desktop/1.0.0": {{status: 503, body: "not out yet"}, {status: 200}}}}
	progress, err := shipTo(t, shelf, oneApp, "--json")
	if err != nil {
		t.Fatal(err)
	}
	raw, err := os.ReadFile(stdout.Name())
	if err != nil {
		t.Fatal(err)
	}
	var result shipResult
	if err := json.Unmarshal(raw, &result); err != nil || result.App != "desktop" {
		t.Fatalf("stdout = %q, want the result object alone (%v)", raw, err)
	}
	if !strings.Contains(progress, "not out yet") {
		t.Fatalf("progress = %q, want the wait on progressOut", progress)
	}
}

func TestShipTrainWaitsForOneAppBeforeTheNext(t *testing.T) {
	shrinkPublishRetries(t, 10*time.Millisecond, time.Minute)
	shelf := &fakeShelf{answers: map[string][]shelfAnswer{"first/1.0.0": {{status: 503}, {status: 200}}}}
	if _, err := shipTo(t, shelf, "version: 1.0.0\napps:\n  - app: first\n    artifact: app.zip\n  - app: second\n    artifact: app.zip\n"); err != nil {
		t.Fatal(err)
	}
	want := "first/1.0.0/artifact/app.zip,first/1.0.0,first/1.0.0,second/1.0.0/artifact/app.zip,second/1.0.0"
	if got := strings.Join(shelf.order, ","); got != want {
		t.Fatalf("PUTs = %s, want %s", got, want)
	}
}
