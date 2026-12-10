// Command prune trims a full extractor snapshot to the tracked protocol files
// declared by route-manifest.json. The rewrite closure of each declared root is
// kept in full; everything else is dropped. Declarations are sliced from the
// extractor output text so the snapshot keeps its generated provenance.
package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"

	"github.com/jhump/protoreflect/desc"
	"github.com/jhump/protoreflect/desc/protoparse"
)

type manifest struct {
	ClientVersion string   `json:"clientVersion"`
	Outputs       []output `json:"outputs"`
}

type output struct {
	Package      string   `json:"package"`
	File         string   `json:"file"`
	RewriteRoots []string `json:"rewriteRoots"`
	Allowlist    []string `json:"allowlist"`
}

func main() {
	input := flag.String("input", "", "directory with the full extractor snapshot")
	manifestPath := flag.String("manifest", "", "route manifest path")
	outputDir := flag.String("output", "", "pruned snapshot directory (required)")
	flag.Parse()
	if *input == "" || *manifestPath == "" || *outputDir == "" {
		fmt.Fprintln(os.Stderr, "usage: prune -input <full-snapshot> -manifest <route-manifest.json> -output <dir>")
		os.Exit(2)
	}
	if err := run(*input, *manifestPath, *outputDir); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(inputDir, manifestPath, outputDir string) error {
	data, err := os.ReadFile(manifestPath)
	if err != nil {
		return fmt.Errorf("read manifest: %w", err)
	}
	var spec manifest
	decoder := json.NewDecoder(strings.NewReader(string(data)))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&spec); err != nil {
		return fmt.Errorf("parse manifest: %w", err)
	}
	if len(spec.Outputs) == 0 {
		return fmt.Errorf("manifest declares no outputs")
	}
	// clientVersion is the baseline the extraction guard compares against;
	// a manifest without it cannot describe a tracked snapshot.
	if spec.ClientVersion == "" {
		return fmt.Errorf("manifest declares no clientVersion")
	}

	parser := protoparse.Parser{ImportPaths: []string{inputDir}}
	if err := os.MkdirAll(outputDir, 0755); err != nil {
		return fmt.Errorf("create output dir: %w", err)
	}
	for _, entry := range spec.Outputs {
		if err := pruneOutput(parser, inputDir, outputDir, entry); err != nil {
			return err
		}
	}
	return nil
}

func pruneOutput(parser protoparse.Parser, inputDir, outputDir string, entry output) error {
	if entry.Package == "" || entry.File == "" {
		return fmt.Errorf("manifest output needs package and file")
	}
	sourceName := strings.ReplaceAll(entry.Package, ".", "_") + ".proto"
	fds, err := parser.ParseFiles(sourceName)
	if err != nil {
		return fmt.Errorf("parse %s: %w", sourceName, err)
	}
	if len(fds) != 1 {
		return fmt.Errorf("%s: expected one file, parsed %d", sourceName, len(fds))
	}
	fd := fds[0]
	if fd.GetPackage() != entry.Package {
		return fmt.Errorf("%s declares package %s, want %s", sourceName, fd.GetPackage(), entry.Package)
	}

	keepMessages, keepEnums, imports, err := closure(fd, entry)
	if err != nil {
		return err
	}

	source, err := os.ReadFile(filepath.Join(inputDir, sourceName))
	if err != nil {
		return fmt.Errorf("read %s: %w", sourceName, err)
	}
	text, kept, err := sliceDeclarations(string(source), keepMessages, keepEnums, imports)
	if err != nil {
		return fmt.Errorf("%s: %w", sourceName, err)
	}
	if len(kept) == 0 {
		return fmt.Errorf("%s: manifest selected no declarations", sourceName)
	}

	path := filepath.Join(outputDir, entry.File)
	if err := os.WriteFile(path, []byte(text), 0644); err != nil {
		return fmt.Errorf("write %s: %w", path, err)
	}
	fmt.Printf("Pruned %s: %d messages, %d enums -> %s\n",
		sourceName, countPackageTypes(keepMessages, entry.Package), countPackageTypes(keepEnums, entry.Package), entry.File)
	return nil
}

// countPackageTypes counts selected declarations owned by pkg. Google import
// types stay in the closure only to record imports; they are not declarations
// of the pruned file.
func countPackageTypes(names map[string]bool, pkg string) int {
	count := 0
	prefix := pkg + "."
	for name := range names {
		if strings.HasPrefix(name, prefix) {
			count++
		}
	}
	return count
}

// closure walks the descriptor graph from the rewrite roots and the route
// allowlist. Rewrite roots must exist; an allowlist entry may name a nested
// type, whose top-level container is kept.
func closure(fd *desc.FileDescriptor, entry output) (map[string]bool, map[string]bool, map[string]bool, error) {
	messages := map[string]bool{}
	enums := map[string]bool{}
	imports := map[string]bool{}
	queued := map[string]bool{}
	queue := make([]desc.Descriptor, 0, len(entry.RewriteRoots)+len(entry.Allowlist))

	pushMessage := func(message *desc.MessageDescriptor) {
		name := message.GetFullyQualifiedName()
		if queued[name] {
			return
		}
		queued[name] = true
		queue = append(queue, message)
	}
	addEnum := func(enum *desc.EnumDescriptor) {
		enums[enum.GetFullyQualifiedName()] = true
		// A nested enum is rendered inside its container message, so the
		// container's fields and their dependencies must be kept as well.
		if parent, ok := enum.GetParent().(*desc.MessageDescriptor); ok {
			pushMessage(parent)
		}
	}

	for _, name := range entry.RewriteRoots {
		message := findMessage(fd, name)
		if message == nil {
			return nil, nil, nil, fmt.Errorf("rewrite root %s is missing from %s", name, fd.GetName())
		}
		pushMessage(message)
	}
	for _, name := range entry.Allowlist {
		if message := findMessage(fd, name); message != nil {
			pushMessage(message)
			continue
		}
		if enum := findEnum(fd, name); enum != nil {
			addEnum(enum)
			continue
		}
		return nil, nil, nil, fmt.Errorf("allowlist entry %s is missing from %s", name, fd.GetName())
	}
	for len(queue) > 0 {
		descriptor := queue[len(queue)-1]
		queue = queue[:len(queue)-1]
		switch typed := descriptor.(type) {
		case *desc.MessageDescriptor:
			messages[typed.GetFullyQualifiedName()] = true
			if parent, ok := typed.GetParent().(*desc.MessageDescriptor); ok {
				pushMessage(parent)
			}
			for _, field := range typed.GetFields() {
				if field.IsMap() {
					if value := field.GetMapValueType(); value != nil {
						if message := value.GetMessageType(); message != nil {
							recordImport(imports, message.GetFile(), fd.GetName())
							pushMessage(message)
						} else if enum := value.GetEnumType(); enum != nil {
							recordImport(imports, enum.GetFile(), fd.GetName())
							addEnum(enum)
						}
					}
					continue
				}
				if message := field.GetMessageType(); message != nil {
					recordImport(imports, message.GetFile(), fd.GetName())
					pushMessage(message)
				} else if enum := field.GetEnumType(); enum != nil {
					recordImport(imports, enum.GetFile(), fd.GetName())
					addEnum(enum)
				}
			}
		case *desc.EnumDescriptor:
			addEnum(typed)
		}
	}
	return messages, enums, imports, nil
}

// recordImport keeps direct external references needed by the selected types.
// Google imports retain their dependencies; other packages are imported only
// when the generator preserved a qualified reference across a name collision.
func recordImport(imports map[string]bool, file *desc.FileDescriptor, currentName string) {
	if file == nil || file.GetName() == currentName {
		return
	}
	if !strings.HasPrefix(file.GetPackage(), "google.") {
		imports[file.GetName()] = true
		return
	}
	for _, dependency := range file.GetDependencies() {
		imports[dependency.GetName()] = true
	}
	imports[file.GetName()] = true
}

func findMessage(fd *desc.FileDescriptor, name string) *desc.MessageDescriptor {
	return walkMessages(fd.GetMessageTypes(), name)
}

func walkMessages(messages []*desc.MessageDescriptor, name string) *desc.MessageDescriptor {
	for _, message := range messages {
		if message.GetFullyQualifiedName() == name || message.GetName() == name {
			return message
		}
		if found := walkMessages(message.GetNestedMessageTypes(), name); found != nil {
			return found
		}
	}
	return nil
}

func findEnum(fd *desc.FileDescriptor, name string) *desc.EnumDescriptor {
	var walk func([]*desc.EnumDescriptor) *desc.EnumDescriptor
	walk = func(enums []*desc.EnumDescriptor) *desc.EnumDescriptor {
		for _, enum := range enums {
			if enum.GetFullyQualifiedName() == name || enum.GetName() == name {
				return enum
			}
		}
		return nil
	}
	if found := walk(fd.GetEnumTypes()); found != nil {
		return found
	}
	for _, message := range fd.GetMessageTypes() {
		if found := walk(message.GetNestedEnumTypes()); found != nil {
			return found
		}
	}
	return nil
}

// topLevelName maps a fully qualified name to the top-level declaration that
// renders it. Nested declarations are emitted inside their parent.
func topLevelName(fullyQualified, pkg string) string {
	rest := strings.TrimPrefix(fullyQualified, pkg+".")
	if index := strings.IndexByte(rest, '.'); index >= 0 {
		return rest[:index]
	}
	return rest
}

// sliceDeclarations returns the file header plus the selected top-level
// declarations, preserving their generated comments.
func sliceDeclarations(source string, messages, enums, imports map[string]bool) (string, []string, error) {
	lines := strings.Split(source, "\n")
	type block struct {
		start int
		end   int
		name  string
		kind  string
	}
	var blocks []block
	for index := 0; index < len(lines); index++ {
		line := lines[index]
		kind := ""
		for _, candidate := range []string{"message ", "enum "} {
			if strings.HasPrefix(line, candidate) {
				kind = strings.TrimSpace(candidate)
				break
			}
		}
		if kind == "" {
			continue
		}
		name := strings.TrimSuffix(strings.TrimSpace(strings.TrimPrefix(line, kind)), "{")
		name = strings.TrimSpace(name)
		end := index + 1
		for ; end < len(lines); end++ {
			if lines[end] == "}" {
				break
			}
		}
		if end >= len(lines) {
			return "", nil, fmt.Errorf("unterminated %s %s", kind, name)
		}
		blocks = append(blocks, block{start: index, end: end, name: name, kind: kind})
		index = end
	}
	if len(blocks) == 0 {
		return "", nil, fmt.Errorf("no top-level declarations")
	}

	pkg := ""
	for _, line := range lines {
		if strings.HasPrefix(line, "package ") {
			pkg = strings.TrimSuffix(strings.TrimPrefix(line, "package "), ";")
			break
		}
	}
	if pkg == "" {
		return "", nil, fmt.Errorf("no package declaration")
	}

	// A selected nested declaration keeps its top-level container.
	topMessages := map[string]bool{}
	for name := range messages {
		topMessages[pkg+"."+topLevelName(name, pkg)] = true
	}
	topEnums := map[string]bool{}
	for name := range enums {
		topEnums[pkg+"."+topLevelName(name, pkg)] = true
	}
	selected := func(entry block) bool {
		full := pkg + "." + entry.name
		switch entry.kind {
		case "message":
			return topMessages[full] || topEnums[full]
		case "enum":
			return topEnums[full] || topMessages[full]
		}
		return false
	}

	headerEnd := blocks[0].start
	for headerEnd > 0 && strings.HasPrefix(lines[headerEnd-1], "//") {
		headerEnd--
	}
	var headerLines []string
	for _, line := range lines[:headerEnd] {
		if strings.HasPrefix(line, `import "`) {
			name := strings.TrimSuffix(strings.TrimPrefix(line, `import "`), `";`)
			if !imports[name] {
				continue
			}
		}
		headerLines = append(headerLines, line)
	}
	header := strings.TrimRight(strings.Join(headerLines, "\n"), "\n")
	header = regexp.MustCompile(`\n{3,}`).ReplaceAllString(header, "\n\n")

	var kept []string
	var bodies []string
	for _, entry := range blocks {
		if !selected(entry) {
			continue
		}
		start := entry.start
		for start > 0 && strings.HasPrefix(lines[start-1], "//") {
			start--
		}
		kept = append(kept, entry.kind+" "+entry.name)
		bodies = append(bodies, strings.Join(lines[start:entry.end+1], "\n"))
	}
	if len(bodies) == 0 {
		return header + "\n", nil, nil
	}
	return header + "\n\n" + strings.Join(bodies, "\n\n") + "\n", kept, nil
}
