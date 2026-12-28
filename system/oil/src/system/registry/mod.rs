pub mod apk;
mod version;

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::error::{OilError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageMetadata {
    pub name: String,
    pub version: String,
    pub description: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub installed_size: u64,
    pub depends: Vec<String>,
    pub provides: Vec<String>,
}

impl PackageMetadata {
    fn satisfies_dependency(&self, dependency: &str, installed_version: &str) -> bool {
        let name = parse_dep_name(dependency);
        let constraint = dependency.trim()[name.len()..].trim();
        if self.name == name && version::satisfies(installed_version, constraint) {
            return true;
        }
        self.provides.iter().any(|provided| {
            if parse_dep_name(provided) != name {
                return false;
            }
            if constraint.is_empty() {
                return true;
            }
            // The index describes this version's provides, not an older installed version's.
            installed_version == self.version
                && provided[name.len()..]
                    .strip_prefix('=')
                    .is_some_and(|provided_version| {
                        version::satisfies(provided_version, constraint)
                    })
        })
    }
}

pub struct PackageIndex<'a> {
    pub packages: &'a [PackageMetadata],
    name_index: HashMap<&'a str, usize>,
    provides_index: HashMap<&'a str, usize>,
}

impl<'a> PackageIndex<'a> {
    pub fn new(packages: &'a [PackageMetadata]) -> Self {
        let mut name_index = HashMap::with_capacity(packages.len());
        let mut provides_index = HashMap::with_capacity(packages.len());

        for (i, pkg) in packages.iter().enumerate() {
            for prov in &pkg.provides {
                provides_index.entry(parse_dep_name(prov)).or_insert(i);
            }
            name_index.entry(pkg.name.as_str()).or_insert(i);
        }

        Self {
            packages,
            name_index,
            provides_index,
        }
    }

    pub fn find(&self, name: &str) -> Option<&'a PackageMetadata> {
        if let Some(&i) = self.name_index.get(name) {
            return Some(&self.packages[i]);
        }
        if let Some(&i) = self.provides_index.get(name) {
            return Some(&self.packages[i]);
        }
        None
    }

    /// Resolve `roots` and their transitive dependencies into install order
    /// (dependencies before dependents). Skips names present in `skip`.
    /// `skip` returns the installed version only for intact packages.
    pub fn resolve_install_order<'s, F: Fn(&str) -> Option<&'s str> + Copy>(
        &self,
        roots: &[String],
        skip: F,
    ) -> Result<Vec<&'a PackageMetadata>> {
        let mut order = Vec::new();
        let mut visiting = HashSet::new();
        let mut scheduled = HashSet::new();

        for root in roots {
            self.visit_install_deps(root, skip, &mut visiting, &mut scheduled, &mut order)?;
        }

        for dependency in roots
            .iter()
            .chain(order.iter().flat_map(|pkg| &pkg.depends))
        {
            if parse_dep_name(dependency).is_empty() {
                continue;
            }
            let installed = |name: &str| skip(name).filter(|_| !scheduled.contains(name));
            if !order
                .iter()
                .any(|pkg| pkg.satisfies_dependency(dependency, &pkg.version))
                && !self.installed_satisfies(dependency, installed)
            {
                return Err(OilError::Install(format!(
                    "conflicting dependency {dependency}"
                )));
            }
        }
        Ok(order)
    }

    fn installed_satisfies<'s, F: Fn(&str) -> Option<&'s str>>(
        &self,
        dependency: &str,
        installed: F,
    ) -> bool {
        let name = parse_dep_name(dependency);
        let constraint = dependency.trim()[name.len()..].trim();
        installed(name).is_some_and(|version| version::satisfies(version, constraint))
            || self.packages.iter().any(|pkg| {
                installed(&pkg.name)
                    .is_some_and(|version| pkg.satisfies_dependency(dependency, version))
            })
    }

    fn visit_install_deps<'s, F: Fn(&str) -> Option<&'s str> + Copy>(
        &self,
        dependency: &str,
        skip: F,
        visiting: &mut HashSet<&'a str>,
        scheduled: &mut HashSet<&'a str>,
        order: &mut Vec<&'a PackageMetadata>,
    ) -> Result<()> {
        let name = parse_dep_name(dependency);
        if self.installed_satisfies(dependency, skip) {
            return Ok(());
        }

        let pkg = self
            .packages
            .iter()
            .filter(|pkg| pkg.name == name)
            .chain(self.packages.iter().filter(|pkg| pkg.name != name))
            .find(|pkg| pkg.satisfies_dependency(dependency, &pkg.version))
            .ok_or_else(|| OilError::FormulaNotFound(dependency.to_string()))?;

        if scheduled.contains(pkg.name.as_str()) {
            return Ok(());
        }

        if visiting.contains(pkg.name.as_str()) {
            return Err(OilError::Install(format!(
                "circular dependency involving {}",
                pkg.name
            )));
        }

        visiting.insert(pkg.name.as_str());

        for dep in &pkg.depends {
            let dep_name = parse_dep_name(dep);
            if dep_name.is_empty() {
                continue;
            }
            self.visit_install_deps(dep, skip, visiting, scheduled, order)?;
        }

        visiting.remove(pkg.name.as_str());
        scheduled.insert(pkg.name.as_str());
        order.push(pkg);
        Ok(())
    }
}

pub fn parse_dep_name(dep: &str) -> &str {
    let token = dep.split_whitespace().next().unwrap_or(dep);
    token.split(['=', '<', '>', '~']).next().unwrap_or(token).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_dep_name() {
        let cases = vec![
            // happy path
            ("libc6", "libc6"),
            // with version and spaces
            ("libc6 (>= 2.17)", "libc6"),
            // with equals constraint
            ("rg=14.1.1-r0", "rg"),
            // with less than constraint
            ("rg<14.1.1-r0", "rg"),
            // with greater than constraint
            ("rg>14.1.1-r0", "rg"),
            // complex edge cases
            ("", ""),
            ("   ", ""),
            (">=1.0.0", ""),
            ("pkg=1.0=2.0", "pkg"),
            ("so:libssl.so.3", "so:libssl.so.3"),
            ("cmd:bash", "cmd:bash"),
            ("  pkg  ", "pkg"),
            // spaces around constraints
            ("pkg = 1.0", "pkg"),
            ("pkg < 1.0", "pkg"),
            ("pkg > 1.0", "pkg"),
            // multiple constraints
            ("pkg=1.0-r0 <2.0", "pkg"),
            // compound constraints
            ("pkg>=1.0", "pkg"),
            ("pkg<=1.0", "pkg"),
            // weird prefixes
            ("!pkg", "!pkg"),
            // missing edge cases
            ("=1.0.0", ""),
            ("<1.0.0", ""),
            (">1.0.0", ""),
            (" = 1.0", ""),
            (" < 1.0", ""),
            ("📦=1.0", "📦"),
            ("name-with-🦀>1.0", "name-with-🦀"),
            ("pkg\t=\n1.0", "pkg"),
            ("pkg\r\n>1.0", "pkg"),
            ("=", ""),
            ("<", ""),
            (">", ""),
            ("<=>", ""),
            ("=pkg", ""),
            ("<pkg", ""),
            (">pkg", ""),
            ("pkg=", "pkg"),
            ("pkg<", "pkg"),
            ("pkg>", "pkg"),
            ("pkg~1.0", "pkg"),
            ("pkg~", "pkg"),
            ("~pkg", ""),
            ("~", ""),
        ];

        for (input, expected) in cases {
            assert_eq!(
                parse_dep_name(input),
                expected,
                "failed on input: '{}'",
                input
            );
        }
    }

    #[test]
    fn test_package_index_find_by_name() {
        let pkgs = vec![
            PackageMetadata {
                name: "curl".to_string(),
                version: "8.0.0".to_string(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec![],
            },
            PackageMetadata {
                name: "libssl3".to_string(),
                version: "3.0.0".to_string(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec!["libssl".to_string()],
            },
        ];
        let index = PackageIndex::new(&pkgs);
        assert!(index.find("curl").is_some());
        assert!(index.find("libssl3").is_some());
        assert!(index.find("libssl").is_some());
        assert!(index.find("nonexistent").is_none());
    }

    #[test]
    fn test_package_index_preserves_first_match_and_input_order() {
        let packages = vec![
            PackageMetadata {
                name: "duplicate".to_string(),
                version: "first".to_string(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec!["virtual".to_string(), "shared".to_string()],
            },
            PackageMetadata {
                name: "virtual".to_string(),
                version: "named".to_string(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec!["shared".to_string()],
            },
            PackageMetadata {
                name: "duplicate".to_string(),
                version: "second".to_string(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec![],
            },
        ];
        let index = PackageIndex::new(&packages);

        assert_eq!(
            index
                .packages
                .iter()
                .map(|pkg| pkg.version.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "named", "second"]
        );
        assert_eq!(index.find("duplicate").unwrap().version, "first");
        assert_eq!(index.find("virtual").unwrap().version, "named");
        assert_eq!(index.find("shared").unwrap().version, "first");
        assert!(PackageIndex::new(&[]).find("").is_none());
    }

    #[test]
    fn test_package_index_find_edge_cases() {
        let empty_index = PackageIndex::new(&[]);
        assert!(empty_index.find("anything").is_none());
        assert!(empty_index.find("").is_none());

        let pkgs = vec![
            PackageMetadata {
                name: "pkgA".to_string(),
                version: "1.0.0".to_string(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec!["providerA".to_string(), "shared".to_string()],
            },
            PackageMetadata {
                name: "providerA".to_string(),
                version: "2.0.0".to_string(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec!["shared".to_string()],
            },
        ];
        let index = PackageIndex::new(&pkgs);

        assert!(index.find("pkga").is_none());

        let found = index.find("providerA").unwrap();
        assert_eq!(found.version, "2.0.0");

        let found_shared = index.find("shared").unwrap();
        assert_eq!(found_shared.version, "1.0.0");
    }

    fn sample_pkg(name: &str, depends: Vec<String>) -> PackageMetadata {
        PackageMetadata {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            description: String::new(),
            download_url: String::new(),
            sha256: None,
            installed_size: 0,
            depends,
            provides: vec![],
        }
    }

    #[test]
    fn test_resolve_install_order_deps_before_dependents() {
        let pkgs = vec![
            sample_pkg("app", vec!["liba".to_string()]),
            sample_pkg("liba", vec![]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let order = index
            .resolve_install_order(&["app".to_string()], |n| {
                skip.contains(n).then_some("1.0.0")
            })
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["liba", "app"]);
    }

    #[test]
    fn test_resolve_install_order_transitive() {
        let pkgs = vec![
            sample_pkg("app", vec!["libb".to_string()]),
            sample_pkg("libb", vec!["liba".to_string()]),
            sample_pkg("liba", vec![]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let order = index
            .resolve_install_order(&["app".to_string()], |n| {
                skip.contains(n).then_some("1.0.0")
            })
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["liba", "libb", "app"]);
    }

    #[test]
    fn test_resolve_install_order_skips_installed() {
        let pkgs = vec![
            sample_pkg("app", vec!["liba".to_string()]),
            sample_pkg("liba", vec![]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip = HashSet::from(["liba".to_string()]);
        let order = index
            .resolve_install_order(&["app".to_string()], |n| {
                skip.contains(n).then_some("1.0.0")
            })
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["app"]);
    }

    #[test]
    fn test_resolve_install_order_circular_dependency() {
        let pkgs = vec![
            sample_pkg("a", vec!["b".to_string()]),
            sample_pkg("b", vec!["a".to_string()]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let result = index
            .resolve_install_order(&["a".to_string()], |n| skip.contains(n).then_some("1.0.0"));
        assert!(result.is_err());
        let err = result.expect_err("circular dep").to_string();
        assert!(err.contains("circular dependency"));
    }

    #[test]
    fn test_resolve_install_order_diamond_dependency() {
        let pkgs = vec![
            sample_pkg("a", vec!["b".to_string(), "c".to_string()]),
            sample_pkg("b", vec!["d".to_string()]),
            sample_pkg("c", vec!["d".to_string()]),
            sample_pkg("d", vec![]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let order = index
            .resolve_install_order(&["a".to_string()], |n| skip.contains(n).then_some("1.0.0"))
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["d", "b", "c", "a"]);
    }

    #[test]
    fn test_resolve_install_order_multiple_roots() {
        let pkgs = vec![
            sample_pkg("app1", vec!["liba".to_string()]),
            sample_pkg("app2", vec!["libb".to_string(), "liba".to_string()]),
            sample_pkg("liba", vec![]),
            sample_pkg("libb", vec![]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let order = index
            .resolve_install_order(&["app1".to_string(), "app2".to_string()], |n| {
                skip.contains(n).then_some("1.0.0")
            })
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["liba", "app1", "libb", "app2"]);
    }

    #[test]
    fn test_resolve_install_order_not_found() {
        let pkgs = vec![
            sample_pkg("app", vec!["liba".to_string()]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let result = index.resolve_install_order(&["app".to_string()], |n| {
            skip.contains(n).then_some("1.0.0")
        });
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), OilError::FormulaNotFound(_)));
    }

    #[test]
    fn test_resolve_install_order_not_found_names_missing_dep() {
        let pkgs = vec![sample_pkg("app", vec!["nonexistent".to_string()])];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let result = index.resolve_install_order(&["app".to_string()], |n| {
            skip.contains(n).then_some("1.0.0")
        });
        assert!(result.is_err());
        match result.unwrap_err() {
            OilError::FormulaNotFound(name) => assert_eq!(name, "nonexistent"),
            _ => panic!("expected FormulaNotFound"),
        }
    }

    #[test]
    fn test_resolve_install_order_shared_dependency() {
        let pkgs = vec![
            sample_pkg("app1", vec!["libshared".to_string()]),
            sample_pkg("app2", vec!["libshared".to_string()]),
            sample_pkg("libshared", vec![]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let order = index
            .resolve_install_order(&["app1".to_string(), "app2".to_string()], |n| {
                skip.contains(n).then_some("1.0.0")
            })
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["libshared", "app1", "app2"]);
    }

    #[test]
    fn resolves_constrained_dependencies_using_installed_and_candidate_versions() {
        let mut runtime = sample_pkg("runtime", vec![]);
        runtime.version = "2".into();
        let packages = vec![
            sample_pkg("app", vec!["runtime>=2".into()]),
            sample_pkg("runtime", vec![]),
            runtime,
        ];
        let index = PackageIndex::new(&packages);
        for (installed, expected) in [("1", vec!["runtime", "app"]), ("2", vec!["app"])] {
            let order = index
                .resolve_install_order(&["app".into()], |name| {
                    (name == "runtime").then_some(installed)
                })
                .unwrap();
            assert_eq!(
                order
                    .iter()
                    .map(|pkg| pkg.name.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            if installed == "1" {
                assert_eq!(order[0].version, "2");
            }
        }
    }

    #[test]
    fn refuses_a_plan_that_would_invalidate_an_earlier_dependency() {
        let mut newer = sample_pkg("runtime", vec![]);
        newer.version = "2".into();
        let packages = vec![
            sample_pkg("app", vec!["runtime<2".into(), "runtime>=2".into()]),
            sample_pkg("runtime", vec![]),
            newer,
        ];
        let index = PackageIndex::new(&packages);
        for installed in [None, Some("1")] {
            assert!(index
                .resolve_install_order(&["app".into()], |name| {
                    (name == "runtime").then_some(installed).flatten()
                })
                .is_err());
        }
        assert!(index
            .resolve_install_order(&["runtime<2".into(), "runtime>=2".into()], |_| None)
            .is_err());
    }

    #[test]
    fn constrained_virtual_dependencies_use_advertised_versions_of_intact_installed_providers() {
        let mut first = sample_pkg("first-runtime", vec![]);
        first.version = "9".into();
        first.provides = vec!["runtime-api=1".into()];
        let mut second = sample_pkg("second-runtime", vec![]);
        second.provides = vec!["runtime-api=2".into()];
        let mut unversioned = sample_pkg("unversioned-runtime", vec![]);
        unversioned.version = "99".into();
        unversioned.provides = vec!["runtime-api".into()];
        let packages = vec![
            sample_pkg("app", vec!["runtime-api>=2".into()]),
            first,
            unversioned,
            second,
        ];
        let index = PackageIndex::new(&packages);
        for (name, version, expected) in [
            ("first-runtime", "9", vec!["second-runtime", "app"]),
            ("unversioned-runtime", "99", vec!["second-runtime", "app"]),
            ("second-runtime", "0.9", vec!["second-runtime", "app"]),
            ("second-runtime", "1.0.0", vec!["app"]),
        ] {
            let order = index
                .resolve_install_order(&["app".into()], |candidate| {
                    (candidate == name).then_some(version)
                })
                .unwrap();
            assert_eq!(
                order
                    .iter()
                    .map(|pkg| pkg.name.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn test_resolve_install_order_empty_dep_name() {
        let pkgs = vec![
            sample_pkg("app", vec!["".to_string(), ">1.0".to_string()]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip: HashSet<String> = HashSet::new();
        let order = index
            .resolve_install_order(&["app".to_string()], |n| {
                skip.contains(n).then_some("1.0.0")
            })
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["app"]);
    }

    #[test]
    fn test_resolve_install_order_skip_requested_root() {
        let pkgs = vec![
            sample_pkg("app", vec!["liba".to_string()]),
            sample_pkg("liba", vec![]),
        ];
        let index = PackageIndex::new(&pkgs);
        let skip = HashSet::from(["app".to_string()]);
        let order = index
            .resolve_install_order(&["app".to_string()], |n| {
                skip.contains(n).then_some("1.0.0")
            })
            .expect("resolve order");
        let names: Vec<&str> = order.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, Vec::<&str>::new());
    }

    #[test]
    fn test_resolve_install_order_canonicalizes_provider_aliases() {
        let mut provider = sample_pkg("runtime", vec![]);
        provider.provides = vec!["virtual-runtime=2".to_string()];
        let pkgs = vec![
            sample_pkg("app", vec!["virtual-runtime>=2".to_string()]),
            provider,
        ];
        let index = PackageIndex::new(&pkgs);
        let order = index
            .resolve_install_order(
                &[
                    "app".to_string(),
                    "runtime".to_string(),
                    "virtual-runtime".to_string(),
                ],
                |_| None,
            )
            .expect("aliases schedule their provider only once");
        assert_eq!(
            order
                .iter()
                .map(|pkg| pkg.name.as_str())
                .collect::<Vec<_>>(),
            vec!["runtime", "app"]
        );

        let mut second_provider = sample_pkg("installed-runtime", vec![]);
        second_provider.provides = vec!["virtual-runtime=2".to_string()];
        let mut pkgs = pkgs;
        pkgs.push(second_provider);
        let index = PackageIndex::new(&pkgs);
        let order = index
            .resolve_install_order(&["app".to_string()], |name| {
                (name == "installed-runtime").then_some("1.0.0")
            })
            .expect("any installed provider satisfies the virtual dependency");
        assert_eq!(
            order
                .iter()
                .map(|pkg| pkg.name.as_str())
                .collect::<Vec<_>>(),
            vec!["app"]
        );
    }

    #[test]
    fn test_resolve_install_order_alias_cycle_and_error_recovery() {
        let mut provider = sample_pkg("runtime", vec!["app".to_string()]);
        provider.provides = vec!["virtual-runtime".to_string()];
        let pkgs = vec![
            sample_pkg("app", vec!["virtual-runtime".to_string()]),
            provider,
            sample_pkg("broken", vec!["missing>=2".to_string()]),
        ];
        let index = PackageIndex::new(&pkgs);
        let err = index
            .resolve_install_order(&["app".to_string()], |_| None)
            .expect_err("cycle through an alias must fail");
        assert!(
            matches!(err, OilError::Install(message) if message == "circular dependency involving app")
        );
        let err = index
            .resolve_install_order(&["broken".to_string()], |_| None)
            .expect_err("missing dependency must fail");
        assert!(matches!(err, OilError::FormulaNotFound(name) if name == "missing>=2"));

        let order = index
            .resolve_install_order(&["app".to_string()], |name| {
                (name == "virtual-runtime").then_some("1.0.0")
            })
            .expect("a new resolution starts clean and honors alias skips");
        assert_eq!(
            order
                .iter()
                .map(|pkg| pkg.name.as_str())
                .collect::<Vec<_>>(),
            vec!["app"]
        );
        let order = index
            .resolve_install_order(&["absent".to_string()], |name| {
                (name == "absent").then_some("1.0.0")
            })
            .expect("skipped names do not need to exist in the index");
        assert!(order.is_empty());
    }
}
