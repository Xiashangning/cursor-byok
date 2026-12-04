// enums.go 解析枚举工厂与压缩对象的配对括号。
package main

import (
	"regexp"
	"strconv"
	"strings"
)

// qtEnumDeclaration 是一次 QT/enumType2 枚举工厂声明的解析中间结果。
type qtEnumDeclaration struct {
	VarName   string
	EnumName  string
	PkgPrefix string
	Values    []EnumValue
	Pos       int
}

// parseQTEnumDeclaration 解析 QT/enumType2 工厂匹配;ok=false 表示该调用不是协议声明。
func parseQTEnumDeclaration(text string, match []int) (qtEnumDeclaration, bool) {
	varName := text[match[2]:match[3]]
	enumName := text[match[10]:match[11]]
	pkgPrefix := ""
	if match[4] >= 0 {
		// 双引号字面量前缀。
		pkgPrefix = text[match[4]:match[5]]
	} else if match[6] >= 0 {
		// 单引号字面量前缀。
		pkgPrefix = text[match[6]:match[7]]
	} else if match[8] >= 0 {
		// 前缀变量。
		prefixVar := text[match[8]:match[9]]
		if strings.Contains(prefixVar, ".") {
			return qtEnumDeclaration{}, false
		}
		pkgPrefix = resolvePkgPrefixVar(text, prefixVar, match[0])
	}
	bracketStart := match[1] - 1
	if bracketStart < 0 || bracketStart >= len(text) || text[bracketStart] != '[' {
		return qtEnumDeclaration{}, false
	}
	return qtEnumDeclaration{
		VarName:   varName,
		EnumName:  enumName,
		PkgPrefix: pkgPrefix,
		Values:    extractEnumValues(text, bracketStart),
		Pos:       match[0],
	}, true
}

// extractEnums 从旧式和工厂式声明中提取枚举。
func extractEnums(text string, moduleStarts []int) []Enum {
	var enums []Enum
	enumExists := func(typeName, varName string, moduleStart int) bool {
		for _, existing := range enums {
			if existing.TypeName == typeName && existing.VarName == varName && existing.ModuleStart == moduleStart {
				return true
			}
		}
		return false
	}

	// 匹配任意包中的 setEnumType(XXX, "xxx.v1.EnumName", [...]) 枚举声明。
	// JS 变量名可以包含 $ 符号
	enumRe := regexp.MustCompile(`setEnumType\s*\(\s*([\w$]+)\s*,\s*"([\w.]+)"\s*,\s*\[`)

	matches := enumRe.FindAllStringSubmatchIndex(text, -1)
	for _, match := range matches {
		varName := text[match[2]:match[3]]
		typeName := text[match[4]:match[5]]

		// 提取枚举值数组。
		bracketStart := match[1] - 1
		values := extractEnumValues(text, bracketStart)

		pkg, shortName := parseTypeName(typeName)
		enum := Enum{
			TypeName:    typeName,
			VarName:     varName,
			Values:      values,
			Package:     pkg,
			ShortName:   shortName,
			Pos:         match[0],
			ModuleStart: moduleStartForPos(moduleStarts, match[0]),
		}
		enums = append(enums, enum)
	}

	// 匹配现代 @bufbuild/protobuf 工厂形式，例如 Role=A.makeEnum("aiserver.v1.InferenceMessageRole",[{...}])。
	// 未压缩构建会在 = 与模块路径之间插入 /*@__PURE__*/ 注释,必须容忍。
	enumFactoryRe := regexp.MustCompile(`([\w$]+)\s*=\s*` + pureAnnotation + `[\w$.]+\.makeEnum\s*\(\s*["']([\w.]+)["']\s*,\s*\[`)
	factoryMatches := enumFactoryRe.FindAllStringSubmatchIndex(text, -1)
	for _, match := range factoryMatches {
		varName := text[match[2]:match[3]]
		typeName := text[match[4]:match[5]]
		if enumExists(typeName, varName, moduleStartForPos(moduleStarts, match[0])) {
			continue
		}

		bracketStart := match[1] - 1
		if bracketStart < 0 || bracketStart >= len(text) || text[bracketStart] != '[' {
			continue
		}

		pkg, shortName := parseTypeName(typeName)
		enums = append(enums, Enum{
			TypeName:    typeName,
			VarName:     varName,
			Values:      extractEnumValues(text, bracketStart),
			Package:     pkg,
			ShortName:   shortName,
			Pos:         match[0],
			ModuleStart: moduleStartForPos(moduleStarts, match[0]),
		})
	}

	// Cursor 3.22 压缩 bundle 的 QT 枚举工厂:
	// const E=(0,a.QT)(n.proto3,c,"EnumName",[[0,"VAL"],[1,"VAL2"]],1)。
	// 调用目标可能是 (0,a.QT) 或 (0,r(8592).QT);RE2 不支持反向引用,包前缀按字面量/变量两分支匹配。
	for _, match := range qtEnumFactoryRe.FindAllStringSubmatchIndex(text, -1) {
		decl, ok := parseQTEnumDeclaration(text, match)
		if !ok {
			continue
		}
		if decl.PkgPrefix == "" || !strings.Contains(decl.PkgPrefix, ".") {
			activeCoverageDeclarations = append(activeCoverageDeclarations, coverageDeclaration{
				Kind:        "enum",
				Pos:         decl.Pos,
				ModuleStart: moduleStartForPos(moduleStarts, decl.Pos),
				ShortName:   decl.EnumName,
				Reason:      "package prefix unresolved",
			})
			continue
		}
		typeName := decl.PkgPrefix + decl.EnumName
		activeCoverageDeclarations = append(activeCoverageDeclarations, coverageDeclaration{
			Kind:        "enum",
			Pos:         decl.Pos,
			ModuleStart: moduleStartForPos(moduleStarts, decl.Pos),
			ShortName:   decl.EnumName,
			TypeName:    typeName,
		})
		if enumExists(typeName, decl.VarName, moduleStartForPos(moduleStarts, decl.Pos)) {
			continue
		}

		pkg, shortName := parseTypeName(typeName)
		enums = append(enums, Enum{
			TypeName:    typeName,
			VarName:     decl.VarName,
			Values:      decl.Values,
			Package:     pkg,
			ShortName:   shortName,
			Pos:         decl.Pos,
			ModuleStart: moduleStartForPos(moduleStarts, decl.Pos),
		})
	}

	return enums
}

// findMatchingBrace 查找花括号块的结束位置。
func findMatchingBrace(text string, start int) int {
	depth := 0
	for i := start; i < len(text); i++ {
		if text[i] == '{' {
			depth++
		} else if text[i] == '}' {
			depth--
			if depth == 0 {
				return i + 1
			}
		}
	}
	return -1
}

// extractEnumValues 从数组起点解析枚举值。
func extractEnumValues(text string, start int) []EnumValue {
	// 查找数组的配对结束括号。
	depth := 0
	end := start
	for i := start; i < len(text); i++ {
		if text[i] == '[' {
			depth++
		} else if text[i] == ']' {
			depth--
			if depth == 0 {
				end = i + 1
				break
			}
		}
	}

	arrayText := text[start:end]

	var values []EnumValue
	valueRe := regexp.MustCompile(`\{\s*no:\s*(\d+)\s*,\s*name:\s*"([^"]+)"`)

	matches := valueRe.FindAllStringSubmatch(arrayText, -1)
	for _, m := range matches {
		no, _ := strconv.Atoi(m[1])
		values = append(values, EnumValue{No: no, Name: m[2]})
	}

	// QT 工厂使用紧凑数组对 [[0,"VAL"],[1,"VAL2"]]。
	if len(values) == 0 {
		pairRe := regexp.MustCompile(`\[\s*(\d+)\s*,\s*"([^"]+)"\s*\]`)
		for _, m := range pairRe.FindAllStringSubmatch(arrayText, -1) {
			no, _ := strconv.Atoi(m[1])
			values = append(values, EnumValue{No: no, Name: m[2]})
		}
	}

	return values
}

// resolvePkgPrefixVar 解析包前缀变量(const c="agent.v1.")。
// 变量与使用处同属一个 webpack 模块;按模块边界而不是固定字节窗口查找。
func resolvePkgPrefixVar(text string, prefixVar string, beforePos int) string {
	if strings.Contains(prefixVar, ".") {
		// 形如 n.proto3 不可能是前缀变量,直接失败。
		return ""
	}
	moduleStart := moduleStartForPos(activeModuleStarts, beforePos)
	searchStart := moduleStart
	if searchStart < 0 || searchStart > beforePos {
		searchStart = max(0, beforePos-200000)
	}
	moduleEnd := moduleEndForPos(activeModuleStarts, beforePos, len(text))
	return resolvePackageVariable(text, prefixVar, searchStart, moduleEnd, beforePos)
}
