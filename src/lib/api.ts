// Typed wrappers around invoke() — single point of contact between frontend and Rust.

import { invoke } from '@tauri-apps/api/core';
import type {
  CopySkillResult,
  DropInstallResult,
  HistoryData,
  InstallGithubRequest,
  InstallGithubResult,
  InstalledSkill,
  SearchResult,
  SkillsSearchItem,
} from './types';

export async function searchGithub(url: string, agent: string): Promise<SearchResult> {
  return invoke<SearchResult>('search_github', { url, agent });
}

export async function searchSkills(query: string): Promise<SkillsSearchItem[]> {
  return invoke<SkillsSearchItem[]>('search_skills', { query });
}

export async function installGithubSkills(
  requests: InstallGithubRequest[],
  agent: string,
  onprogress?: (result: InstallGithubResult, index: number) => void
): Promise<InstallGithubResult[]> {
  const results: InstallGithubResult[] = [];
  for (const [index, request] of requests.entries()) {
    const [result] = await invoke<InstallGithubResult[]>('install_github_skills', {
      requests: [request],
      agent,
    });
    if (!result) throw new Error('Installer returned no result.');
    results.push(result);
    onprogress?.(result, index);
  }
  return results;
}

export async function installDroppedPaths(
  paths: string[],
  agent: string
): Promise<DropInstallResult[]> {
  return invoke<DropInstallResult[]>('install_dropped_paths', { paths, agent });
}

export async function getInstalledSkills(agent: string): Promise<InstalledSkill[]> {
  return invoke<InstalledSkill[]>('get_installed_skills', { agent });
}

export async function getHistory(): Promise<HistoryData> {
  return invoke<HistoryData>('get_history'); // Does not need agent right now according to backend
}

export async function getSkillsDir(agent: string): Promise<string> {
  return invoke<string>('get_skills_dir', { agent });
}

export async function deleteSkill(agent: string, skillName: string): Promise<void> {
  return invoke<void>('delete_skill', { agent, skillName });
}

export async function copyAllSkills(from: string, to: string): Promise<CopySkillResult[]> {
  return invoke<CopySkillResult[]>('copy_all_skills', { from, to });
}
