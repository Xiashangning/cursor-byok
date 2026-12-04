// prune 的行为测试:闭包、allowlist、嵌套容器、map 与失败路径。
package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/jhump/protoreflect/desc/protoparse"
)

const demoProto = `syntax = "proto3";

package demo.v1;

message Root {
  Nested nested = 1;
  map<string, Leaf> leaves = 2;
  Kind kind = 3;
}

message Nested {
  message Deep {
    string value = 1;
  }
  Deep deep = 1;
}

message Leaf {
  string text = 1;
}

message Unused {
  string text = 1;
}

enum Kind {
  KIND_UNSPECIFIED = 0;
  KIND_ONE = 1;
}

service Demo {
  rpc Call(Root) returns (Leaf) {}
}

service UnusedService {
  rpc Call(Unused) returns (Unused) {}
}
`

func writeFixture(t *testing.T, proto, manifestText string) (input, manifestPath, output string) {
	t.Helper()
	root := t.TempDir()
	input = filepath.Join(root, "full")
	output = filepath.Join(root, "pruned")
	if err := os.MkdirAll(input, 0755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(input, "demo_v1.proto"), []byte(proto), 0644); err != nil {
		t.Fatal(err)
	}
	manifestPath = filepath.Join(root, "route-manifest.json")
	if err := os.WriteFile(manifestPath, []byte(manifestText), 0644); err != nil {
		t.Fatal(err)
	}
	return input, manifestPath, output
}

func readPruned(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func TestPruneKeepsRewriteClosureAndAllowlist(t *testing.T) {
	input, manifestPath, output := writeFixture(t, demoProto, `{
  "clientVersion": "test",
  "outputs": [{
    "package": "demo.v1",
    "file": "demo_v1.proto",
    "rewriteRoots": ["demo.v1.Root"],
    "allowlist": ["demo.v1.Kind"]
  }]
}`)
	if err := run(input, manifestPath, output); err != nil {
		t.Fatal(err)
	}
	pruned := readPruned(t, filepath.Join(output, "demo_v1.proto"))
	for _, kept := range []string{"message Root", "message Nested", "message Leaf", "enum Kind"} {
		if !strings.Contains(pruned, kept) {
			t.Errorf("pruned snapshot is missing %q:\n%s", kept, pruned)
		}
	}
	for _, dropped := range []string{"message Unused", "service Demo", "service UnusedService"} {
		if strings.Contains(pruned, dropped) {
			t.Errorf("pruned snapshot kept %q:\n%s", dropped, pruned)
		}
	}
	if strings.Contains(pruned, "message Deep") != strings.Contains(pruned, "message Nested") {
		t.Errorf("nested declaration lost its container:\n%s", pruned)
	}

	parsed, err := (&protoparse.Parser{ImportPaths: []string{output}}).ParseFiles("demo_v1.proto")
	if err != nil {
		t.Fatalf("pruned snapshot does not parse: %v\n%s", err, pruned)
	}
	if len(parsed) != 1 {
		t.Fatalf("expected one parsed file, got %d", len(parsed))
	}
}

func TestPruneIsIdempotent(t *testing.T) {
	input, manifestPath, output := writeFixture(t, demoProto, `{
  "clientVersion": "test",
  "outputs": [{
    "package": "demo.v1",
    "file": "demo_v1.proto",
    "rewriteRoots": ["demo.v1.Root"]
  }]
}`)
	if err := run(input, manifestPath, output); err != nil {
		t.Fatal(err)
	}
	second := filepath.Join(filepath.Dir(output), "pruned-again")
	if err := run(output, manifestPath, second); err != nil {
		t.Fatal(err)
	}
	first := readPruned(t, filepath.Join(output, "demo_v1.proto"))
	again := readPruned(t, filepath.Join(second, "demo_v1.proto"))
	if first != again {
		t.Errorf("second prune changed the snapshot:\nfirst:\n%s\nagain:\n%s", first, again)
	}
}

func TestPruneFailsOnMissingRewriteRoot(t *testing.T) {
	input, manifestPath, output := writeFixture(t, demoProto, `{
  "clientVersion": "test",
  "outputs": [{
    "package": "demo.v1",
    "file": "demo_v1.proto",
    "rewriteRoots": ["demo.v1.Absent"]
  }]
}`)
	err := run(input, manifestPath, output)
	if err == nil || !strings.Contains(err.Error(), "rewrite root demo.v1.Absent is missing") {
		t.Fatalf("expected missing rewrite root error, got %v", err)
	}
}

func TestPruneFailsOnMissingAllowlistEntry(t *testing.T) {
	input, manifestPath, output := writeFixture(t, demoProto, `{
  "clientVersion": "test",
  "outputs": [{
    "package": "demo.v1",
    "file": "demo_v1.proto",
    "rewriteRoots": ["demo.v1.Root"],
    "allowlist": ["demo.v1.Absent"]
  }]
}`)
	err := run(input, manifestPath, output)
	if err == nil || !strings.Contains(err.Error(), "allowlist entry demo.v1.Absent is missing") {
		t.Fatalf("expected missing allowlist error, got %v", err)
	}
}

func TestPruneRejectsPackageMismatch(t *testing.T) {
	input, manifestPath, output := writeFixture(t, demoProto, `{
  "clientVersion": "test",
  "outputs": [{
    "package": "other.v1",
    "file": "other_v1.proto",
    "rewriteRoots": ["other.v1.Root"]
  }]
}`)
	if err := run(input, manifestPath, output); err == nil {
		t.Fatal("expected package mismatch to fail")
	}
}

func TestPruneKeepsQualifiedCrossPackageImport(t *testing.T) {
	input, manifestPath, output := writeFixture(t, `syntax = "proto3";
package aiserver.v1;
import "agent_v1.proto";
message CursorRule {
  string name = 1;
}
message RunInferenceRunReady {
  repeated agent.v1.CursorRule non_file_rules = 6;
}
`, `{
  "clientVersion": "test",
  "outputs": [{
    "package": "aiserver.v1",
    "file": "demo_v1.proto",
    "rewriteRoots": [],
    "allowlist": ["aiserver.v1.RunInferenceRunReady"]
  }]
}`)
	agentProto := []byte("syntax = \"proto3\";\npackage agent.v1;\nmessage CursorRule {\n  string content = 2;\n}\n")
	if err := os.Rename(filepath.Join(input, "demo_v1.proto"), filepath.Join(input, "aiserver_v1.proto")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(input, "agent_v1.proto"), agentProto, 0644); err != nil {
		t.Fatal(err)
	}
	if err := run(input, manifestPath, output); err != nil {
		t.Fatal(err)
	}
	pruned := readPruned(t, filepath.Join(output, "demo_v1.proto"))
	if !strings.Contains(pruned, `import "agent_v1.proto";`) {
		t.Fatalf("qualified cross-package import was dropped:\n%s", pruned)
	}
	if err := os.WriteFile(filepath.Join(output, "agent_v1.proto"), agentProto, 0644); err != nil {
		t.Fatal(err)
	}
	parser := protoparse.Parser{ImportPaths: []string{output}}
	if _, err := parser.ParseFiles("demo_v1.proto"); err != nil {
		t.Fatalf("pruned qualified reference does not parse: %v\n%s", err, pruned)
	}
}

func TestCountPackageTypesExcludesImportClosure(t *testing.T) {
	names := map[string]bool{
		"demo.v1.Root":           true,
		"demo.v1.Root.Nested":    true,
		"google.protobuf.Struct": true,
		"google.protobuf.Value":  true,
		"other.v1.Message":       true,
	}
	if got := countPackageTypes(names, "demo.v1"); got != 2 {
		t.Fatalf("countPackageTypes = %d, want 2", got)
	}
	if got := countPackageTypes(names, "other.v1"); got != 1 {
		t.Fatalf("countPackageTypes(other.v1) = %d, want 1", got)
	}
}
