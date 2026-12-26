{
  automaticHost = true;
  pools = [
    "fast"
    "bulk"
  ];
  render = true;
  nesting = true;
  virtualMachines = true;
  radio = (import ../../guests/home-assistant/network.nix).bridge;
  budgets = {
    prod = {
      # Admission limit. Running all guests at their limits overcommits RAM.
      memory = "32GiB";
      disk = {
        fast = "2560GiB";
        bulk = "8TiB";
      };
    };
    test = {
      memory = "12GiB";
      cpu = 8;
      disk = {
        fast = "512GiB";
        bulk = "1TiB";
      };
    };
  };
}
