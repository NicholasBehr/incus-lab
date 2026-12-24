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
      # Five application guests (20 GiB) and the local Kafka broker (2 GiB).
      memory = "22GiB";
      disk = {
        fast = "2560GiB";
        bulk = "8TiB";
      };
    };
    test = {
      memory = "6GiB";
      cpu = 8;
      disk = {
        fast = "512GiB";
        bulk = "1TiB";
      };
    };
  };
}
